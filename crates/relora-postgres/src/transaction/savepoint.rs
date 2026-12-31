//! Savepoints: nested recovery inside a transaction.

use std::sync::Arc;

use relora_core::{Error, Result};

use super::{AbortedError, Transaction, guarded, record_aborted};

impl Transaction {
    /// Runs `f` inside a savepoint: releases it on `Ok`, rolls back
    /// to it on `Err` (including `?` early return) and propagates
    /// the error. Savepoints nest: the closure receives the same
    /// `&mut Transaction` and may open further savepoints.
    ///
    /// This is the recovery mechanism for statement errors: a
    /// statement error aborts the transaction (see
    /// [`Transaction::commit`]), but rolling back to a
    /// savepoint established *before* the error restores the
    /// outer transaction. If the closure catches a statement
    /// error itself and returns `Ok`, the savepoint still
    /// rolls back and `savepoint` returns that statement
    /// error — the outer transaction is usable again, and
    /// the caller may catch the savepoint error and continue.
    /// An error that happened *before* the savepoint cannot
    /// be recovered this way (`SAVEPOINT` itself fails in an
    /// aborted transaction).
    ///
    /// Cancellation *inside* the savepoint is recoverable:
    /// a statement future dropped mid-flight in the closure
    /// (caught timeout/`select!` loss) records an unknown
    /// abort, so if the closure then returns `Ok` this
    /// rolls back to the savepoint, restores the outer
    /// transaction, and returns [`Error::UnknownOutcome`]
    /// (or the drained actual error) — the caller may catch
    /// it and continue the outer transaction. Rolling back
    /// waits for the cancelled statement to finish
    /// server-side, exactly as the next statement on the
    /// connection would; if that wait drains the cancelled
    /// statement's error instead of sending the rollback,
    /// the rollback is retried on the now-idle connection
    /// before recovery is given up on.
    ///
    /// Cancelling the savepoint future *itself* is not
    /// savepoint-scoped: dropping/aborting it after first
    /// poll poisons the whole transaction (commit rolls
    /// back with [`Error::UnknownOutcome`]; see the
    /// cancellation notes on [`Transaction`]). There is no
    /// way to cancel just the savepoint and keep the outer
    /// transaction.
    ///
    /// # Errors
    ///
    /// Propagates the closure's error after rolling back to the
    /// savepoint, the caught statement error (or
    /// [`Error::UnknownOutcome`] for a caught cancellation)
    /// when the closure returned `Ok` over an aborted
    /// savepoint, or a database error from savepoint
    /// management.
    #[tracing::instrument(skip_all)]
    pub async fn savepoint<T, F>(&mut self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        // In-flight guard (audit HIGH): dropping this
        // future mid-savepoint — caught timeout of the
        // savepoint itself, at any point including closure
        // execution with no statement in flight — records
        // an unknown abort, so a later commit cannot
        // silently commit/roll back the savepoint's work
        // while reporting success.
        let state = Arc::clone(&self.aborted);
        guarded(state, "savepoint", self.savepoint_inner(f)).await
    }

    /// [`Transaction::savepoint`] without the in-flight
    /// guard; see its docs.
    async fn savepoint_inner<T, F>(&mut self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        self.savepoint_counter += 1;
        // Identifier is generated from a counter only — safe.
        let name = format!("relora_sp_{}", self.savepoint_counter);
        let prior_aborted = self.aborted_snapshot();
        // Tracked: if the transaction was already aborted,
        // SAVEPOINT fails (25P02) and the first error stays
        // recorded for commit.
        self.execute_internal(&format!("SAVEPOINT {name}")).await?;
        match f(self).await {
            Ok(value) => {
                if self.aborted_snapshot().is_some() && prior_aborted.is_none() {
                    // The closure caught a statement error and
                    // returned Ok over an aborted savepoint.
                    // Roll back to the savepoint to recover the
                    // outer transaction, then surface the
                    // original error — never release-and-Ok.
                    match self.rollback_to_savepoint(&name).await {
                        Ok(()) => {
                            let aborted = self.aborted_snapshot();
                            self.restore_aborted(prior_aborted);
                            self.release_after_rollback(&name).await;
                            return Err(aborted.map_or_else(
                                || Error::invalid_query("transaction aborted inside savepoint"),
                                AbortedError::into_error,
                            ));
                        }
                        Err(rollback_err) => {
                            tracing::warn!(
                                error = %rollback_err,
                                "rollback to savepoint failed after caught \
                                 statement error; transaction stays aborted"
                            );
                            // The rollback helper already
                            // recorded any drained actual
                            // error, upgrading the unknown
                            // placeholder; recording again is
                            // a no-op safeguard.
                            record_aborted(&self.aborted, &rollback_err);
                            return Err(self.aborted_snapshot().map_or_else(
                                || Error::invalid_query("transaction aborted inside savepoint"),
                                AbortedError::into_error,
                            ));
                        }
                    }
                }
                match self
                    .execute_internal_raw(&format!("RELEASE SAVEPOINT {name}"))
                    .await
                {
                    Ok(()) => Ok(value),
                    Err(release_err) => {
                        // RELEASE itself failed (e.g. a deferred
                        // constraint, or a stream producer
                        // drained an aborting error while
                        // RELEASE waited for the connection,
                        // leaving RELEASE to fail with the
                        // 25P02 echo): try to recover the
                        // outer transaction, record the error
                        // if not, and surface the recorded
                        // root error when there is one.
                        let recorded = self.aborted_snapshot();
                        let prior_was_none = prior_aborted.is_none();
                        match self.rollback_to_savepoint(&name).await {
                            Ok(()) => {
                                self.restore_aborted(prior_aborted);
                                self.release_after_rollback(&name).await;
                            }
                            Err(_) => record_aborted(&self.aborted, &release_err),
                        }
                        Err(match recorded {
                            Some(root) if prior_was_none => root.into_error(),
                            _ => release_err,
                        })
                    }
                }
            }
            Err(err) => {
                let rollback = self.rollback_to_savepoint(&name).await;
                if let Err(rollback_err) = rollback {
                    tracing::warn!(
                        error = %rollback_err,
                        "rollback to savepoint failed; propagating original error"
                    );
                    record_aborted(&self.aborted, &rollback_err);
                } else {
                    // Recovered: the outer transaction is back
                    // to its pre-savepoint state.
                    self.restore_aborted(prior_aborted);
                    // Release after rollback-to so the savepoint
                    // does not linger for the rest of the tx.
                    self.release_after_rollback(&name).await;
                }
                Err(err)
            }
        }
    }

    /// Rolls back to savepoint `name`, retrying after a
    /// drained cancellation before giving up (audit HIGH).
    ///
    /// When a statement inside the savepoint was cancelled
    /// client-side, it may still be running server-side.
    /// The first `ROLLBACK TO SAVEPOINT` then never reaches
    /// the server: sqlx first waits for the connection to
    /// become ready, draining the cancelled statement, and
    /// if that statement errors server-side (statement
    /// timeout, serialization failure, ...) the drain
    /// returns *its* error and the rollback SQL is never
    /// sent — the transaction stays aborted and every
    /// later statement fails with 25P02. But the drain
    /// leaves the connection idle, and `ROLLBACK TO
    /// SAVEPOINT` is legal in an aborted transaction, so
    /// retrying it recovers the outer transaction.
    ///
    /// Every failed attempt's error is recorded first
    /// ([`record_aborted`]: a drained actual error upgrades
    /// the unknown placeholder, the first known error
    /// wins, 25P02 never upgrades), so callers surface the
    /// real cause even when a retry then succeeds. The
    /// retry is bounded: each attempt consumes at least
    /// one pending error/`ReadyForQuery` batch from the
    /// connection, and a rollback that genuinely fails
    /// (savepoint gone, connection dead) fails the same
    /// way on every attempt, so a small cap distinguishes
    /// "drained, now idle" from "unrecoverable" without
    /// looping. The last attempt's error is returned.
    async fn rollback_to_savepoint(&self, name: &str) -> Result<()> {
        /// Attempts: one to drain a cancelled statement,
        /// one to actually roll back on the idle
        /// connection, plus headroom for a cancelled
        /// statement that left more than one pending
        /// protocol batch (prepare + execute) to drain.
        const MAX_ATTEMPTS: u32 = 4;
        let sql = format!("ROLLBACK TO SAVEPOINT {name}");
        let mut last_err = None;
        for attempt in 1..=MAX_ATTEMPTS {
            match self.execute_internal_raw(&sql).await {
                Ok(()) => return Ok(()),
                Err(err) => {
                    record_aborted(&self.aborted, &err);
                    if attempt < MAX_ATTEMPTS {
                        tracing::debug!(
                            error = %err,
                            attempt,
                            "rollback to savepoint attempt failed; \
                             retrying after drain"
                        );
                    }
                    last_err = Some(err);
                }
            }
        }
        Err(last_err.unwrap_or_else(|| Error::invalid_query("rollback to savepoint failed")))
    }

    /// Releases a savepoint after rolling back to it, so it
    /// does not linger for the rest of the transaction. A
    /// failure here aborts the transaction again, so it is
    /// recorded — never silently ignored, or commit could
    /// silently roll back over it.
    async fn release_after_rollback(&self, name: &str) {
        if let Err(err) = self
            .execute_internal_raw(&format!("RELEASE SAVEPOINT {name}"))
            .await
        {
            tracing::warn!(
                error = %err,
                "release after rollback to savepoint failed; \
                 transaction stays aborted"
            );
            record_aborted(&self.aborted, &err);
        }
    }
}

//! [`Transaction`]: one connection, explicit commit/rollback,
//! savepoints for nesting, and isolation options.

use std::sync::Arc;

use relora_core::{Error, OwnedSql, RawRow, Result, Value};
use sqlx::Postgres;
use tokio::sync::Mutex;

use crate::database::statement_timeout_ms;
use crate::error_map::map_error;
use crate::execute::{execute_on, fetch_rows_on};

mod aborted;
mod executor;
mod options;
mod raw;

#[cfg(test)]
mod tests;

pub(crate) use aborted::{AbortedError, AbortedState, guarded, record_aborted};
pub use options::{IsolationLevel, TxOptions};

/// An open Postgres transaction on a single connection.
///
/// Implements [`relora_core::Executor`] with `&self` methods (internally
/// serialized), so the same builder/Active Record code runs inside
/// and outside transactions. [`Transaction::commit`] and
/// [`Transaction::rollback`] consume the transaction — use after
/// commit is a compile error. Dropping without either rolls back
/// (sqlx queues the rollback; prefer explicit handling or the
/// closure form [`Database::transaction`](crate::Database::transaction)).
///
/// Nesting is via [`Transaction::savepoint`], not nested `BEGIN`.
///
/// # Cancellation
///
/// Dropping a `Transaction` without commit/rollback rolls it
/// back before the connection is reused (sqlx queues the
/// rollback; the pooled connection is reset before reuse), so
/// aborting a task that owns the transaction — or a
/// [`Database::transaction`](crate::Database::transaction)
/// closure future — never commits partial work and never
/// permanently poisons the pool.
///
/// One caveat, verified by integration test: cancelling
/// *mid-statement* does not interrupt the statement on the
/// server (sqlx sends no Postgres cancel request). The queued
/// rollback runs only after the statement finishes server-side,
/// so that one pooled connection is unavailable until then —
/// with `max_connections = 1` the next acquire waits. A
/// `statement_timeout` (pool- or transaction-level) bounds
/// that wait and is recommended wherever cancellation is
/// expected.
///
/// *Caught* cancellation is handled, not silent: dropping a
/// statement future mid-flight inside a transaction (a
/// client-side timeout, a `select!` losing branch) and then
/// returning `Ok` from the closure does **not** commit. The
/// statement may still fail server-side and abort the
/// transaction, so an in-flight guard records an unknown
/// abort and commit rolls back, returning
/// [`Error::UnknownOutcome`] — or the actual statement
/// error, if it is drained from the connection afterwards
/// (a drained serialization failure/deadlock therefore
/// still retries). The guard arms on first poll, so this
/// is conservative: a future dropped before its statement
/// reached the server, or one whose statement in fact
/// succeeded server-side, also rolls back with
/// `UnknownOutcome` (a false positive). To cancel scoped
/// work and keep the outer transaction, run it in
/// [`Transaction::savepoint`]: a statement cancelled inside
/// the savepoint rolls back to it and the outer transaction
/// stays usable. Cancelling the savepoint future itself,
/// however, poisons the whole transaction the same way —
/// there is no way to cancel just a savepoint and keep the
/// outer transaction.
///
/// The one unknowable case is cancellation racing
/// [`Transaction::commit`] itself: if `COMMIT` already reached
/// the server, the transaction may have committed even though
/// the caller never saw the result. Design such callers to
/// reconcile (e.g. idempotency keys) instead of assuming
/// rollback.
pub struct Transaction {
    // `Arc` so a streaming producer task can own the mutex (and
    // thus the connection) while the consumer holds only the
    // stream; the stream still borrows `&Transaction`, so
    // commit/rollback cannot race a live stream in safe code.
    inner: Arc<Mutex<Option<sqlx::Transaction<'static, Postgres>>>>,
    savepoint_counter: u64,
    /// First aborting statement error, if any (see
    /// [`AbortedError`]). Shared with streaming producers.
    aborted: AbortedState,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("savepoints_created", &self.savepoint_counter)
            .field("aborted", &self.aborted_snapshot().is_some())
            .finish_non_exhaustive()
    }
}

impl Transaction {
    /// Wraps a begun sqlx transaction.
    pub(crate) fn new(tx: sqlx::Transaction<'static, Postgres>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Some(tx))),
            savepoint_counter: 0,
            aborted: Arc::new(std::sync::Mutex::new(None)),
        }
    }

    /// Applies options as the first statements: `SET TRANSACTION`
    /// (must precede any other statement to take effect), then
    /// `SET LOCAL statement_timeout`.
    pub(crate) async fn apply_options(&mut self, options: &TxOptions) -> Result<()> {
        if let Some(sql) = options.set_transaction_sql() {
            self.execute_internal(&sql).await?;
        }
        if let Some(timeout) = options.statement_timeout {
            // Validated by TxOptions::validate before BEGIN; the
            // value interpolated here is the resulting integer
            // millisecond count only — no user text.
            let ms = statement_timeout_ms(timeout)?;
            self.execute_internal(&format!("SET LOCAL statement_timeout = {ms}"))
                .await?;
        }
        Ok(())
    }

    /// The recorded aborting error, if the transaction is
    /// in Postgres' aborted state.
    fn aborted_snapshot(&self) -> Option<AbortedError> {
        self.aborted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Restores the aborted state to `snapshot` (savepoint
    /// rollback recovery).
    fn restore_aborted(&self, snapshot: Option<AbortedError>) {
        *self
            .aborted
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Records an aborting statement error, if any, and
    /// passes the result through. Every statement executed
    /// on this transaction funnels through here.
    fn track<T>(&self, result: Result<T>) -> Result<T> {
        if let Err(err) = &result {
            record_aborted(&self.aborted, err);
        }
        result
    }

    /// Commits the transaction, consuming it.
    ///
    /// If any statement inside the transaction failed and
    /// the error was caught without recovering through a
    /// savepoint, the transaction is in Postgres' aborted
    /// state and `COMMIT` would silently roll back. Commit
    /// therefore rolls back explicitly and returns the
    /// *original* statement error instead of `Ok` (audit
    /// CRITICAL) — so a caught serialization failure or
    /// deadlock still surfaces as
    /// [`Error::SerializationFailure`] / [`Error::Deadlock`]
    /// and whole-transaction retry still triggers. To
    /// recover from a statement error inside a transaction,
    /// run the fallible work in [`Transaction::savepoint`].
    ///
    /// The same applies to *caught cancellation*: a
    /// statement future dropped mid-flight records an
    /// unknown abort (see the cancellation notes on
    /// [`Transaction`]), so commit rolls back and returns
    /// [`Error::UnknownOutcome`] — unless rolling back
    /// drains the cancelled statement's actual error from
    /// the connection, in which case that known error (and
    /// its retryability) is returned instead.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] if already finished,
    /// the original aborting statement error (or
    /// [`Error::UnknownOutcome`]) when the transaction is
    /// aborted, or the mapped database error when commit
    /// itself fails (for example a deferred constraint or
    /// serialization failure at `COMMIT`).
    #[tracing::instrument(skip_all)]
    pub async fn commit(mut self) -> Result<()> {
        // Take the connection first, *then* snapshot the
        // aborted state: `take_inner` waits for a stream
        // producer still draining after its stream was
        // dropped, and that drain may record the aborting
        // error while we wait. Snapshotting first would
        // miss it and COMMIT would silently roll back
        // while reporting success.
        let tx = self.take_inner().await?;
        if let Some(aborted) = self.aborted_snapshot() {
            if let Err(err) = tx.rollback().await {
                let rollback_err = map_error("roll back aborted transaction", err);
                // Drained actual error: rolling back first
                // drains any cancelled statement still in
                // flight on the connection; when that surfaces
                // its real error, prefer it over the unknown
                // placeholder (record_aborted's upgrade rule:
                // a known error replaces Unknown, 25P02 does
                // not). A known original error always wins.
                if aborted.is_unknown() {
                    record_aborted(&self.aborted, &rollback_err);
                    if let Some(upgraded) = self.aborted_snapshot()
                        && !upgraded.is_unknown()
                    {
                        return Err(upgraded.into_error());
                    }
                }
                tracing::warn!(
                    error = %rollback_err,
                    "rollback of aborted transaction failed; \
                     returning original statement error"
                );
            }
            return Err(aborted.into_error());
        }
        tx.commit()
            .await
            .map_err(|err| map_error("commit transaction", err))?;
        tracing::debug!("transaction committed");
        Ok(())
    }

    /// Rolls back the transaction, consuming it.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] if already finished, or the
    /// mapped database error when rollback fails.
    #[tracing::instrument(skip_all)]
    pub async fn rollback(mut self) -> Result<()> {
        let tx = self.take_inner().await?;
        tx.rollback()
            .await
            .map_err(|err| map_error("roll back transaction", err))?;
        tracing::debug!("transaction rolled back");
        Ok(())
    }

    /// Takes the inner sqlx transaction out, erroring if finished.
    /// Waits for the mutex: a streaming producer that is still
    /// releasing the connection after its stream was dropped
    /// finishes first, so commit/rollback never race it.
    async fn take_inner(&mut self) -> Result<sqlx::Transaction<'static, Postgres>> {
        self.inner
            .lock()
            .await
            .take()
            .ok_or_else(|| Error::invalid_query("transaction already finished"))
    }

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

    /// Atomic batch under a savepoint, backing
    /// `Executor::fetch_rows_atomic` (`insert_many`): every
    /// statement runs on this transaction's connection while
    /// holding its mutex, a failure rolls back to the
    /// savepoint and restores the pre-batch aborted state (so
    /// the outer transaction stays usable and the caller may
    /// catch the error and continue), and success releases
    /// the savepoint. Cancellation mid-batch records an
    /// unknown abort like any in-flight statement, so commit
    /// rolls back instead of guessing.
    pub(crate) async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> Result<()> + Send + 'a,
    {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let name = format!("relora_atomic_{}", COUNTER.fetch_add(1, Ordering::Relaxed));
        let state = Arc::clone(&self.aborted);
        guarded(state, "atomic batch", async {
            let prior_aborted = self.aborted_snapshot();
            let mut guard = self.inner.lock().await;
            let tx = guard
                .as_mut()
                .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
            // Counter-derived identifier, never caller input.
            if let Err(err) = execute_on(tx, &format!("SAVEPOINT {name}"), Vec::new()).await {
                record_aborted(&self.aborted, &err);
                return Err(err);
            }
            let mut batches = Vec::with_capacity(statements.len());
            let mut failure = None;
            for (sql, params) in statements {
                match fetch_rows_on(tx, sql.as_str(), params).await {
                    Ok(rows) => batches.push(rows),
                    Err(err) => {
                        failure = Some(err);
                        break;
                    }
                }
            }
            // Validation inside the savepoint: its error
            // rolls the batch back like a statement error,
            // restoring the pre-batch aborted state below.
            let failure = failure.or_else(|| validate(&batches).err());
            match failure {
                None => {
                    match execute_on(tx, &format!("RELEASE SAVEPOINT {name}"), Vec::new()).await {
                        Ok(_) => Ok(batches),
                        Err(release_err) => {
                            // Deferred constraint at release, or
                            // the aborted echo: try to recover
                            // the outer transaction, record the
                            // error if recovery fails.
                            let recovered = execute_on(
                                tx,
                                &format!("ROLLBACK TO SAVEPOINT {name}"),
                                Vec::new(),
                            )
                            .await
                            .is_ok()
                                && execute_on(tx, &format!("RELEASE SAVEPOINT {name}"), Vec::new())
                                    .await
                                    .is_ok();
                            if recovered {
                                self.restore_aborted(prior_aborted);
                            } else {
                                record_aborted(&self.aborted, &release_err);
                            }
                            Err(release_err)
                        }
                    }
                }
                Some(err) => {
                    let recovered =
                        execute_on(tx, &format!("ROLLBACK TO SAVEPOINT {name}"), Vec::new())
                            .await
                            .is_ok()
                            && execute_on(tx, &format!("RELEASE SAVEPOINT {name}"), Vec::new())
                                .await
                                .is_ok();
                    if recovered {
                        // Outer transaction is back to its
                        // pre-batch state; the batch error is
                        // the caller's to catch.
                        self.restore_aborted(prior_aborted);
                    } else {
                        record_aborted(&self.aborted, &err);
                    }
                    Err(err)
                }
            }
        })
        .await
    }

    /// Executes a parameterless internal statement, recording
    /// an aborting error (`SET TRANSACTION`, `SAVEPOINT`).
    async fn execute_internal(&self, sql: &str) -> Result<()> {
        let result = self.execute_internal_raw(sql).await;
        self.track(result)
    }

    /// Executes a parameterless internal statement without
    /// aborted-state recording. Savepoint rollback/release
    /// management uses this: those statements *transition*
    /// the aborted state, and their failures are recorded
    /// explicitly by [`Transaction::savepoint`] only when
    /// recovery failed.
    async fn execute_internal_raw(&self, sql: &str) -> Result<()> {
        // In-flight guard (audit HIGH): internal statements
        // (SAVEPOINT, ROLLBACK TO / RELEASE, SET ...) dropped
        // mid-flight record an unknown abort exactly like
        // user statements — their outcome decides whether
        // the transaction is aborted/recovered, so commit
        // must not guess.
        let state = Arc::clone(&self.aborted);
        guarded(state, "transaction statement", async {
            let mut guard = self.inner.lock().await;
            let tx = guard
                .as_mut()
                .ok_or_else(|| Error::invalid_query("transaction already finished"))?;
            execute_on(tx, sql, Vec::new()).await.map(|_| ())
        })
        .await
    }
}

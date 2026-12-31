//! Locking entry: detached connection holding `BEGIN IMMEDIATE`.

use sqlx::pool::PoolConnection;
use sqlx::sqlite::SqliteConnection;
use sqlx::{Sqlite, SqlitePool};

use super::db::{
    is_busy, lock_deadline, reset_session, rollback_open_transaction, rollback_quietly,
    sleep_before_lock_retry,
};
use super::keepalive::main_is_in_memory;
use super::{acquire_before_deadline, drain_idle_connections};
use crate::error::{Error, Result};
use crate::migrator::Migrator;

impl Migrator {
    /// Detached connection with `busy_timeout` set from
    /// `lock_timeout` and `BEGIN IMMEDIATE` held, plus —
    /// for an in-memory database — a keepalive pooled
    /// connection the caller must hold until after the
    /// detached connection closes (audit10 M1, see module
    /// docs). Detaching keeps the changed pragma out of
    /// the pool; dropping the connection releases the
    /// write lock.
    pub(super) async fn locked_sqlite_connection(
        &self,
        pool: &SqlitePool,
    ) -> Result<(SqliteConnection, Option<PoolConnection<Sqlite>>)> {
        self.options().validate()?;
        // One deadline bounds the whole entry (audit11
        // M1): pool acquires, in-memory detection,
        // keepalive acquire, entry rollback/reset, and
        // `BEGIN IMMEDIATE`. Shared-cache in-memory locks
        // return `SQLITE_LOCKED` immediately, bypassing
        // the `busy_timeout` set from `lock_timeout`, so
        // every step is retried until this deadline and
        // contention past it is [`Error::LockTimeout`] —
        // never an instant cryptic database error, and
        // never a hang on the pool's acquire timeout
        // while a concurrent migrator holds the pool.
        let deadline = lock_deadline(self.options());
        let mut backoff = std::time::Duration::from_millis(2);
        let mut pooled =
            acquire_before_deadline(pool, deadline, self.options(), "acquire connection").await?;
        // Audit10 M1: detect an in-memory `main` before
        // detaching or mutating anything, so the refusal
        // leaves the database exactly as found. Detection
        // itself can hit the schema lock, so it retries
        // until the entry deadline.
        // Idle connections drained to clear poison
        // (audit12 M1), held until entry completes: one
        // becomes the keepalive if one is needed, the
        // rest return to the pool only after
        // `BEGIN IMMEDIATE` is held, so none can be
        // re-checked-out and re-poisoned mid-entry.
        let mut drained_idle: Vec<PoolConnection<Sqlite>> = Vec::new();
        let in_memory = loop {
            match main_is_in_memory(&mut pooled).await {
                Ok(in_memory) => break in_memory,
                Err(error) if is_busy(&error) => {
                    // The lock may be held by a poisoned
                    // idle connection (open transaction
                    // returned to the pool) while the
                    // runner connection is clean: detection
                    // itself is schema-locked, so entry
                    // cannot even learn whether it needs a
                    // keepalive. Drain *all* idle
                    // connections and roll each one's
                    // poison back, then retry detection —
                    // draining only one leaves a poisoned
                    // connection hiding behind clean idle
                    // ones holding the lock (audit12 M1).
                    // Repeat on every contended retry: a
                    // connection returned to the pool
                    // during the wait can be the poison.
                    // Checked-out connections are never
                    // touched — a concurrent migrator
                    // holding the lock is waited out below.
                    if drain_idle_connections(pool, &mut drained_idle).await > 0 {
                        continue;
                    }
                    if !sleep_before_lock_retry(deadline, &mut backoff).await {
                        return Err(Error::LockTimeout {
                            timeout_ms: self.options().lock_timeout_ms(),
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        };
        // The keepalive is acquired second and held open
        // for the whole run; it returns to the pool after
        // the detached connection closes. On the error
        // paths below it drops after `conn` (reverse
        // declaration order), so the database survives
        // the detached connection's close either way.
        if in_memory && pool.options().get_max_connections() < 2 {
            return Err(Error::InMemoryPoolTooSmall {
                max_connections: pool.options().get_max_connections(),
            });
        }
        // Roll back poison on the runner connection
        // before acquiring the keepalive: a poisoned idle
        // connection holding the schema lock would
        // otherwise block the keepalive's connect (its
        // connect pragmas hit `SQLITE_LOCKED`) and entry
        // would wait on its own poison (audit11 M1).
        // The max-connections refusal above still leaves
        // the database untouched.
        rollback_open_transaction(&mut pooled).await;
        let mut keepalive = if in_memory {
            match drained_idle.pop() {
                Some(candidate) => Some(candidate),
                None => Some(
                    acquire_before_deadline(
                        pool,
                        deadline,
                        self.options(),
                        "acquire keepalive connection for in-memory database \
                         (raise max_connections or release pooled connections)",
                    )
                    .await?,
                ),
            }
        } else {
            // A file database needs no keepalive; the
            // drained idle connections stay held until
            // entry completes (below), then return to
            // the pool.
            None
        };
        if let Some(keepalive) = keepalive.as_mut() {
            // A poisoned idle connection can be the
            // keepalive: if raw SQL left a transaction
            // open on it, it holds the very lock entry is
            // about to wait for, and holding it unqueried
            // would self-deadlock until the deadline.
            // Roll the poison back, exactly as entry does
            // on the runner connection (audit9 M1); a
            // pooled connection has no legitimate owner
            // mid-transaction.
            rollback_open_transaction(keepalive).await;
        }
        let mut conn = pooled.detach();
        loop {
            // Audit9 M1: roll back a transaction raw SQL
            // left open on the pooled connection first —
            // inside it the reset below is not actually
            // outside a transaction (`foreign_keys`
            // no-ops, clearing `temp_store_directory` can
            // fail, `synchronous` cannot change) and
            // `BEGIN IMMEDIATE` cannot start. Best-effort:
            // no open transaction is the normal case and
            // `ROLLBACK` errors then.
            rollback_open_transaction(&mut conn).await;
            // Baseline session state before BEGIN (the
            // only point where `foreign_keys` takes
            // effect): a pooled connection poisoned by
            // earlier raw SQL, or a previous migration,
            // must not leak into this run. The connection
            // is detached, so the reset never leaks back
            // into the pool either. Reset and BEGIN are
            // one retry unit: both are idempotent, and
            // either can hit the shared-cache lock.
            let entry = async {
                reset_session(&mut conn, self.options(), true).await?;
                super::db::exec(&mut conn, "BEGIN IMMEDIATE", "begin immediate").await
            }
            .await;
            match entry {
                Ok(()) => break,
                Err(error) if is_busy(&error) => {
                    // Same audit12 M1 drain as detection:
                    // a poisoned idle connection can block
                    // reset/`BEGIN IMMEDIATE` without ever
                    // blocking detection (e.g. an open
                    // write transaction with no DDL), and
                    // one returned to the pool during the
                    // wait can be the poison. Drain all
                    // idle, roll each back, hold until
                    // entry completes; checked-out
                    // connections (a concurrent migrator)
                    // are waited out.
                    if drain_idle_connections(pool, &mut drained_idle).await > 0 {
                        continue;
                    }
                    if !sleep_before_lock_retry(deadline, &mut backoff).await {
                        return Err(Error::LockTimeout {
                            timeout_ms: self.options().lock_timeout_ms(),
                        });
                    }
                }
                Err(error) => return Err(error),
            }
        }
        if let Some(keepalive) = keepalive.as_mut() {
            // `cache=private` detection (audit11 M1 low):
            // while the runner holds `BEGIN IMMEDIATE`, a
            // shared-cache keepalive cannot begin its own
            // write transaction; a private-cache one can,
            // because it is a different database. Refuse
            // before anything applies instead of migrating
            // one connection's private database. Any other
            // probe outcome (read-only, …) is inconclusive
            // and the run proceeds to its normal error.
            if super::db::exec(keepalive, "BEGIN IMMEDIATE", "probe shared cache")
                .await
                .is_ok()
            {
                rollback_open_transaction(keepalive).await;
                rollback_quietly(&mut conn).await;
                return Err(Error::InMemoryPrivateCache);
            }
        }
        // Entry complete: `BEGIN IMMEDIATE` is held (and
        // the private-cache probe passed), so the drained
        // idle connections can return to the pool. The
        // keepalive, if any, is held by the caller for
        // the whole run.
        drop(drained_idle);
        Ok((conn, keepalive))
    }
}

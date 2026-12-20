//! Advisory-lock acquisition for the migrator: detached session,
//! identity-verified cleanup guard construction, lock wait with
//! timeout, tracking-table creation under the lock.
//!
//! Split from `migrator` for the file-size standard (audit A3-M1);
//! behavior unchanged.

use std::time::{Duration, Instant};

use sqlx::{PgPool, Row as _};

use crate::db::{LOCK_KEY, LockedSession, ensure_table};
use crate::error::{Error, Result};
use crate::report::MigratorOptions;

/// Acquires a dedicated connection holding the advisory lock.
///
/// The connection is detached from the pool: it is never returned
/// while possibly holding the session lock. Callers must end with
/// `finish_locked`; if the future is cancelled, dropping the
/// detached connection closes the session and Postgres releases
/// the lock (audit H2).
///
/// Caveat: session advisory locks require a direct connection or
/// `PgBouncer` in session-pooling mode. Under `PgBouncer` transaction
/// pooling the lock does not reliably serialize migrators; run
/// migrations against a direct/session endpoint.
pub(crate) async fn locked_connection(
    pool: &PgPool,
    options: &MigratorOptions,
) -> Result<LockedSession> {
    let conn = pool
        .acquire()
        .await
        .map_err(|e| Error::database("acquire connection", e))?;
    let mut conn = conn.detach();
    // Identify the session before anything can strand it: set a
    // unique application_name marker and read pid + backend_start,
    // then construct the Drop guard immediately. Cancellation at
    // any later point (lock wait, ensure_table) is then covered
    // by identity-verified cleanup (audit A2-M3).
    let app_marker = format!(
        "relora-migrator:{}:{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let identity: std::result::Result<(i32, String), sqlx::Error> = async {
        sqlx::query("SELECT set_config('application_name', $1, false)")
            .bind(&app_marker)
            .execute(&mut conn)
            .await?;
        let row = sqlx::query(
            "SELECT pid, backend_start::text AS backend_start                  FROM pg_stat_activity WHERE pid = pg_backend_pid()",
        )
        .fetch_one(&mut conn)
        .await?;
        Ok((
            row.try_get("pid")?,
            row.try_get("backend_start")?,
        ))
    }
    .await;
    let (backend_pid, backend_start) = match identity {
        Ok(identity) => identity,
        Err(error) => {
            let _ = sqlx::Connection::close(conn).await;
            return Err(Error::database("identify migration session", error));
        }
    };
    let session = LockedSession::new(conn, pool.clone(), backend_pid, backend_start, app_marker);
    let mut guard = session.guard().await;
    let conn = match guard.conn() {
        Ok(conn) => conn,
        Err(error) => {
            drop(guard);
            session.finish().await;
            return Err(error);
        }
    };
    let deadline = Instant::now() + options.lock_timeout;
    loop {
        let locked: bool = match sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(LOCK_KEY)
            .fetch_one(&mut *conn)
            .await
        {
            Ok(locked) => locked,
            Err(e) => {
                drop(guard);
                session.finish().await;
                return Err(Error::database("acquire advisory lock", e));
            }
        };
        if locked {
            session.mark_lock_acquired();
            break;
        }
        if Instant::now() >= deadline {
            drop(guard);
            session.finish().await;
            return Err(Error::LockTimeout {
                timeout_ms: u64::try_from(options.lock_timeout.as_millis()).unwrap_or(u64::MAX),
            });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Create the tracking table only under the lock, avoiding a
    // concurrent CREATE TABLE race.
    if let Err(error) = ensure_table(conn).await {
        drop(guard);
        session.finish().await;
        return Err(error);
    }
    drop(guard);
    Ok(session)
}

//! SQLite tracking-table and per-migration execution helpers
//! for [`super`].

use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

use sqlx::sqlite::SqliteConnection;
use sqlx::{AssertSqlSafe, Row as _};

use crate::error::{Error, Result};
use crate::migration::Migration;
use crate::report::AppliedMigration;

mod readback;

use readback::reset_readback_pragmas;

// Tracking-table references are `main.`-qualified
// throughout: a temp table of the same name on a
// poisoned pooled connection must never shadow the
// real tracking table (audit9 M1, status read).
const CREATE_TABLE: &str = "CREATE TABLE IF NOT EXISTS main._relora_migrations (\
    version INTEGER PRIMARY KEY, \
    name TEXT NOT NULL, \
    checksum TEXT NOT NULL, \
    applied_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), \
    execution_ms INTEGER, \
    success INTEGER NOT NULL DEFAULT 1 CHECK (success IN (0,1)), \
    repair_note TEXT, \
    repaired_at TEXT)";

/// Deadline for one lock wait: `lock_timeout` from now.
pub(super) fn lock_deadline(options: &crate::report::MigratorOptions) -> tokio::time::Instant {
    tokio::time::Instant::now() + options.lock_timeout
}

/// Sleeps one backoff step before a lock retry, capped
/// at the deadline. Returns `false` when the deadline
/// has passed and the caller must surface
/// [`Error::LockTimeout`].
pub(super) async fn sleep_before_lock_retry(
    deadline: tokio::time::Instant,
    backoff: &mut Duration,
) -> bool {
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return false;
    }
    tokio::time::sleep((*backoff).min(deadline - now)).await;
    *backoff = (*backoff * 2).min(Duration::from_millis(25));
    true
}

/// Maps lock contention to [`Error::LockTimeout`],
/// passing other errors (and an existing
/// [`Error::LockTimeout`]) through.
pub(super) fn map_lock_timeout(error: Error, options: &crate::report::MigratorOptions) -> Error {
    if matches!(error, Error::LockTimeout { .. }) {
        error
    } else if is_busy(&error) {
        Error::LockTimeout {
            timeout_ms: options.lock_timeout_ms(),
        }
    } else {
        error
    }
}

/// Runs one idempotent step, retrying SQLite lock
/// contention until `deadline`, then surfaces
/// [`Error::LockTimeout`] (audit11 M1).
///
/// Shared-cache in-memory table/schema locks return
/// `SQLITE_LOCKED_SHAREDCACHE` immediately — SQLite's
/// busy handler, and thus the `busy_timeout` the runner
/// sets from `lock_timeout`, does not cover them — so
/// without this retry a contended migrator entry
/// (reset, `BEGIN IMMEDIATE`, tracking-table read)
/// failed instantly with a cryptic database error
/// instead of waiting `lock_timeout`, and a concurrent
/// migrator never got the chance to proceed after the
/// first committed. On a file database the busy handler
/// already waits inside the first attempt and the
/// deadline has passed when it returns, so no retry
/// happens and the total wait is unchanged. Only
/// idempotent steps (single statements, reads, resets,
/// lock acquires) go through here; migration SQL is
/// retried only inside its savepoint, where rollback
/// makes the retry safe.
pub(super) async fn retry_busy_until<T, F>(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    deadline: tokio::time::Instant,
    mut attempt: F,
) -> Result<T>
where
    F: for<'a> FnMut(
        &'a mut SqliteConnection,
    ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
{
    let mut backoff = Duration::from_millis(2);
    loop {
        match attempt(&mut *conn).await {
            Err(error) if is_busy(&error) => {
                if !sleep_before_lock_retry(deadline, &mut backoff).await {
                    return Err(Error::LockTimeout {
                        timeout_ms: options.lock_timeout_ms(),
                    });
                }
            }
            result => return result,
        }
    }
}

/// [`retry_busy_until`] with a fresh `lock_timeout`
/// deadline.
pub(super) async fn retry_busy<T, F>(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    attempt: F,
) -> Result<T>
where
    F: for<'a> FnMut(
        &'a mut SqliteConnection,
    ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
{
    retry_busy_until(conn, options, lock_deadline(options), attempt).await
}

/// Applies one migration. On entry and exit the connection
/// holds `BEGIN IMMEDIATE`; a `no-transaction` migration
/// temporarily commits and re-acquires it (see module docs).
pub(super) async fn apply_one_sqlite(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
) -> Result<AppliedMigration> {
    let started = Instant::now();
    if migration.up_no_transaction() {
        // Persist prior work, then dirty-record under a fresh
        // write lock before releasing it for execution.
        commit(conn, options, "commit before no-transaction migration").await?;
        begin_immediate(conn, options).await?;
        insert_record(conn, migration, options, None, false)
            .await
            .map_err(|source| dirty_record_failed(migration, source))?;
        commit(conn, options, "commit dirty record").await?;
        if let Err(error) = exec(
            conn,
            &migration.up_sql,
            &format!("apply migration {}", migration.version),
        )
        .await
        {
            reset_session_quietly(conn, options, true).await;
            // Re-acquire the write lock so the caller's
            // commit/rollback bookkeeping has a transaction to
            // end; the dirty row stays and blocks later runs.
            let _ = begin_immediate(conn, options).await;
            // No-transaction SQL cannot be retried safely
            // (it may have partially applied), but lock
            // contention is still LockTimeout, not a
            // cryptic database error.
            return Err(map_lock_timeout(error, options));
        }
        if let Err(error) = check_foreign_keys(conn, migration, options).await {
            reset_session_quietly(conn, options, true).await;
            let _ = begin_immediate(conn, options).await;
            return Err(error);
        }
        // Session state the migration changed (attachments,
        // temp objects, any pragma form the pre-scan cannot
        // see) is reset while still outside a transaction —
        // the only point `foreign_keys` can be restored —
        // before the tracking update re-acquires the lock.
        if let Err(error) = retry_busy(conn, options, |conn| {
            let options = options.clone();
            Box::pin(async move { reset_session(conn, &options, true).await })
        })
        .await
        {
            let _ = begin_immediate(conn, options).await;
            return Err(error);
        }
        begin_immediate(conn, options).await?;
        let elapsed = elapsed_ms(started);
        let version = migration.version;
        retry_busy(conn, options, |conn| {
            Box::pin(async move {
                sqlx::query(
                    "UPDATE main._relora_migrations SET success = 1, execution_ms = ? WHERE version = ?",
                )
                .bind(elapsed)
                .bind(version)
                .execute(conn)
                .await
                .map_err(|e| Error::database("mark migration successful", e))?;
                Ok(())
            })
        })
        .await
        .map_err(|source| dirty_record_failed(migration, source))?;
        return fetch_record(conn, options, migration.version).await;
    }
    // Transactional migration under lock contention
    // (audit11 M1): a pre-existing reader on a table the
    // migration touches makes its SQL fail
    // `SQLITE_LOCKED` instantly on a shared-cache
    // in-memory database, bypassing `busy_timeout`.
    // Rolling back to the savepoint makes retrying the
    // whole migration safe, so contention is waited out
    // until the lock deadline instead of surfacing as a
    // cryptic database error.
    let deadline = lock_deadline(options);
    let mut backoff = Duration::from_millis(2);
    loop {
        exec(conn, "SAVEPOINT relora_migration", "savepoint").await?;
        let result = async {
            exec(
                conn,
                &migration.up_sql,
                &format!("apply migration {}", migration.version),
            )
            .await?;
            check_foreign_keys(conn, migration, options).await?;
            insert_record(conn, migration, options, Some(elapsed_ms(started)), true).await
        }
        .await;
        match result {
            Ok(()) => {
                retry_busy(conn, options, |conn| {
                    Box::pin(async move {
                        exec(conn, "RELEASE relora_migration", "release savepoint").await
                    })
                })
                .await?;
                retry_busy(conn, options, |conn| {
                    let options = options.clone();
                    Box::pin(async move { reset_session(conn, &options, false).await })
                })
                .await?;
                return fetch_record(conn, options, migration.version).await;
            }
            Err(error) => {
                rollback_to_savepoint(conn, options, deadline).await;
                reset_session_quietly_until(conn, options, false, deadline).await;
                if is_busy(&error) && sleep_before_lock_retry(deadline, &mut backoff).await {
                    continue;
                }
                return Err(map_lock_timeout(error, options));
            }
        }
    }
}

/// No-transaction revert: dirty-record, execute outside
/// a transaction, delete the record (see module docs).
async fn revert_one_no_transaction(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
) -> Result<()> {
    commit(conn, options, "commit before no-transaction revert").await?;
    begin_immediate(conn, options).await?;
    let version = migration.version;
    retry_busy(conn, options, |conn| {
        Box::pin(async move {
            sqlx::query("UPDATE main._relora_migrations SET success = 0 WHERE version = ?")
                .bind(version)
                .execute(conn)
                .await
                .map_err(|e| Error::database("mark migration dirty", e))?;
            Ok(())
        })
    })
    .await
    .map_err(|source| dirty_record_failed(migration, source))?;
    commit(conn, options, "commit dirty record").await?;
    if let Err(error) = exec(
        conn,
        &migration.down_sql,
        &format!("revert migration {}", migration.version),
    )
    .await
    {
        reset_session_quietly(conn, options, true).await;
        let _ = begin_immediate(conn, options).await;
        // No-transaction SQL cannot be retried safely
        // (it may have partially applied), but lock
        // contention is still LockTimeout, not a
        // cryptic database error.
        return Err(map_lock_timeout(error, options));
    }
    if let Err(error) = check_foreign_keys(conn, migration, options).await {
        reset_session_quietly(conn, options, true).await;
        let _ = begin_immediate(conn, options).await;
        return Err(error);
    }
    if let Err(error) = retry_busy(conn, options, |conn| {
        let options = options.clone();
        Box::pin(async move { reset_session(conn, &options, true).await })
    })
    .await
    {
        let _ = begin_immediate(conn, options).await;
        return Err(error);
    }
    begin_immediate(conn, options).await?;
    let version = migration.version;
    retry_busy(conn, options, |conn| {
        Box::pin(async move {
            sqlx::query("DELETE FROM main._relora_migrations WHERE version = ?")
                .bind(version)
                .execute(conn)
                .await
                .map_err(|e| Error::database("delete migration record", e))?;
            Ok(())
        })
    })
    .await
    .map_err(|source| dirty_record_failed(migration, source))?;
    Ok(())
}

/// Reverts one migration; same transaction contract as
/// [`apply_one_sqlite`].
pub(super) async fn revert_one_sqlite(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
) -> Result<()> {
    if migration.down_no_transaction() {
        return revert_one_no_transaction(conn, migration, options).await;
    }
    // Same savepoint-retry under lock contention as
    // `apply_one_sqlite` (audit11 M1).
    let deadline = lock_deadline(options);
    let mut backoff = Duration::from_millis(2);
    loop {
        exec(conn, "SAVEPOINT relora_migration", "savepoint").await?;
        let result = async {
            exec(
                conn,
                &migration.down_sql,
                &format!("revert migration {}", migration.version),
            )
            .await?;
            check_foreign_keys(conn, migration, options).await?;
            sqlx::query("DELETE FROM main._relora_migrations WHERE version = ?")
                .bind(migration.version)
                .execute(&mut *conn)
                .await
                .map_err(|e| Error::database("delete migration record", e))?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => {
                retry_busy(conn, options, |conn| {
                    Box::pin(async move {
                        exec(conn, "RELEASE relora_migration", "release savepoint").await
                    })
                })
                .await?;
                return retry_busy(conn, options, |conn| {
                    let options = options.clone();
                    Box::pin(async move { reset_session(conn, &options, false).await })
                })
                .await;
            }
            Err(error) => {
                rollback_to_savepoint(conn, options, deadline).await;
                reset_session_quietly_until(conn, options, false, deadline).await;
                if is_busy(&error) && sleep_before_lock_retry(deadline, &mut backoff).await {
                    continue;
                }
                return Err(map_lock_timeout(error, options));
            }
        }
    }
}

/// Wraps a tracking-record failure around a no-transaction
/// migration: the database state is unknown/dirty and needs
/// manual inspection plus repair.
fn dirty_record_failed(migration: &Migration, source: Error) -> Error {
    Error::DirtyRecordFailed {
        version: migration.version,
        name: migration.name.clone(),
        source: Box::new(source),
    }
}

/// With `sqlite_disable_foreign_keys`, verifies integrity
/// after a migration via `PRAGMA foreign_key_check` (which
/// checks regardless of the enforcement pragma). Scope: the
/// whole `main` database — every table, including ones the
/// migration never touched, so pre-existing violations
/// fail it too; attached databases are not checked. Any
/// violation fails the migration: transactional ones roll
/// back to their savepoint, no-transaction ones stay dirty.
async fn check_foreign_keys(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
) -> Result<()> {
    if !options.sqlite_disable_foreign_keys {
        return Ok(());
    }
    let violations: Vec<(String, Option<i64>, String, i64)> = retry_busy(conn, options, |conn| {
        Box::pin(async move {
            sqlx::query_as("PRAGMA foreign_key_check")
                .fetch_all(conn)
                .await
                .map_err(|e| Error::database("foreign_key_check", e))
        })
    })
    .await?;
    if violations.is_empty() {
        Ok(())
    } else {
        Err(Error::ForeignKeyCheckFailed {
            version: migration.version,
            name: migration.name.clone(),
            violations: violations.len(),
        })
    }
}

/// Best-effort rollback of a transaction raw SQL left
/// open on the pooled connection (audit9 M1), run on
/// entry — before [`reset_session`] and `BEGIN IMMEDIATE`
/// on the locked paths' detached connection, before the
/// status read on its pooled one. Inside a poisoned open
/// transaction the entry reset's
/// `outside_transaction = true` claim is false:
/// `foreign_keys` is a no-op, clearing
/// `temp_store_directory` fails once temp storage is
/// open, `synchronous` cannot change, and `BEGIN
/// IMMEDIATE` cannot start; a status read would report
/// the uncommitted phantom tracking state as applied.
/// `ROLLBACK` errors when no transaction is active; that
/// expected failure is ignored — if a real transaction
/// somehow survives, the strict reset / `BEGIN
/// IMMEDIATE` (locked paths) or the read (status)
/// surfaces it. Discarding the uncommitted poison is
/// safe: a connection sitting in the pool has no
/// legitimate owner mid-transaction on it.
pub(super) async fn rollback_open_transaction(conn: &mut SqliteConnection) {
    let _ = exec(conn, "ROLLBACK", "rollback open transaction on entry").await;
}

/// Resets the migrator connection to its baseline session
/// state: runner-owned pragmas, no attachments, no temp
/// objects. Run before the initial `BEGIN IMMEDIATE` and
/// after every migration (audit2 medium: one migration —
/// or earlier raw SQL on the pooled connection — must not
/// poison the next). `foreign_keys` follows
/// `sqlite_disable_foreign_keys` and only takes effect
/// outside a transaction, which is why the no-transaction
/// paths reset before re-acquiring the write lock;
/// `journal_mode` is deliberately untouched (a persistent
/// file property with no runner baseline, and setting it
/// in a migration is rejected pre-execution).
/// `synchronous` likewise only resets outside a
/// transaction (SQLite forbids changing it inside one, so
/// a transactional migration cannot have changed it). The
/// batch covers every session pragma the pre-execution
/// scan rejects and matches the `relora-sqlite` pool-reset
/// baseline — including, since audit5,
/// `checkpoint_fullfsync` (the audit3
/// `checkpoint_fullsync` spelling named no real pragma and
/// was silently ignored), `fullfsync`,
/// `empty_result_callbacks`, `encoding` (UTF-8; a no-op
/// once a database's encoding is fixed), plus
/// `activate_extensions` and the debug-build trace
/// pragmas (audit6 L1: `activate_extensions` was
/// rejected by the scan but missing from both reset
/// batches). The read-back resets
/// follow the batch: `page_size` and `auto_vacuum`
/// restored to the database's own current value (a raw
/// change records a session "next" value a later
/// `VACUUM` would apply; restoring the current value
/// neutralizes it without converting the file), and a
/// non-pristine `default_cache_size` persistent cookie
/// cleared (`= 0` reads back as the -2000 default; the
/// session `cache_size` is then re-applied).
/// `temp_store_directory` / `lock_proxy_file` /
/// `data_store_directory` are cleared only when set
/// *and* only outside a transaction (audit8 M1):
/// `temp_store_directory` is process-global, so a
/// second connection can set it mid-run, and clearing
/// it inside the run's transaction fails ("temporary
/// storage cannot be changed from within a
/// transaction") once this connection has temp storage
/// open — an intermittent failure of an
/// otherwise-applied migration (parallel test suites
/// setting it are the same race). `lock_proxy_file`
/// can likewise fail to clear on an open, locked file
/// (locking-style builds), and `data_store_directory`
/// is `temp_store_directory`'s Windows-only
/// process-global twin. A mid-run set is therefore
/// deferred to the next outside-transaction reset
/// (entry or no-transaction), never cleared — or
/// failed on — inside the transaction. Unlike the pool
/// reset these are strict, not best-effort: the runner
/// holds (or is about to take) the write lock and a
/// read-only database cannot be migrated anyway.
/// (`journal_mode` is the one scanned pragma with no
/// baseline here, per above; `hard_heap_limit` and
/// `schema_version` have none because no reset can undo
/// them — process-global and only lowerable via the
/// pragma, and a persistent cookie whose original value
/// is unknowable — so the pre-execution scan rejecting
/// them is the defense.)
pub(super) async fn reset_session(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    outside_transaction: bool,
) -> Result<()> {
    // Detach databases a migration attached (never
    // main/temp).
    let attached: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_database_list WHERE name NOT IN ('main', 'temp')",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Error::database("list attached databases", e))?;
    for name in attached {
        exec(
            conn,
            &format!("DETACH DATABASE {}", quote_sqlite_ident(&name)),
            "detach database after migration",
        )
        .await?;
    }
    // Drop temp objects a migration created; they are
    // connection-local and would shadow real tables for
    // later migrations. The underscore is escaped so user
    // objects like `sqliteXshadow` are not mistaken for
    // internal `sqlite_` objects.
    let temp_objects: Vec<(String, String)> = sqlx::query_as(
        "SELECT type, name FROM sqlite_temp_master WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Error::database("list temp objects", e))?;
    for (kind, name) in temp_objects {
        let keyword = match kind.as_str() {
            "table" => "TABLE",
            "view" => "VIEW",
            "trigger" => "TRIGGER",
            "index" => "INDEX",
            _ => continue,
        };
        exec(
            conn,
            &format!(
                "DROP {keyword} IF EXISTS temp.{}",
                quote_sqlite_ident(&name)
            ),
            "drop temp object after migration",
        )
        .await?;
    }
    let foreign_keys = if options.sqlite_disable_foreign_keys {
        "OFF"
    } else {
        "ON"
    };
    exec(
        conn,
        &format!(
            "PRAGMA foreign_keys = {foreign_keys}; PRAGMA busy_timeout = {}; PRAGMA case_sensitive_like = ON; PRAGMA defer_foreign_keys = OFF; PRAGMA query_only = OFF; PRAGMA ignore_check_constraints = OFF; PRAGMA writable_schema = OFF; PRAGMA locking_mode = NORMAL; PRAGMA trusted_schema = ON; PRAGMA reverse_unordered_selects = OFF; PRAGMA recursive_triggers = OFF; PRAGMA temp_store = DEFAULT; PRAGMA cache_size = -2000; PRAGMA mmap_size = 0; PRAGMA wal_autocheckpoint = 1000; PRAGMA journal_size_limit = -1; PRAGMA automatic_index = ON; PRAGMA cell_size_check = OFF; PRAGMA count_changes = OFF; PRAGMA full_column_names = OFF; PRAGMA short_column_names = ON; PRAGMA legacy_alter_table = OFF; PRAGMA analysis_limit = 0; PRAGMA checkpoint_fullfsync = OFF; PRAGMA fullfsync = OFF; PRAGMA empty_result_callbacks = OFF; PRAGMA encoding = 'UTF-8'; PRAGMA activate_extensions = OFF; PRAGMA parser_trace = OFF; PRAGMA sql_trace = OFF; PRAGMA vdbe_addoptrace = OFF; PRAGMA vdbe_debug = OFF; PRAGMA vdbe_eqp = OFF; PRAGMA vdbe_listing = OFF; PRAGMA vdbe_trace = OFF; PRAGMA read_uncommitted = OFF; PRAGMA secure_delete = OFF; PRAGMA cache_spill = ON; PRAGMA max_page_count = 4294967294; PRAGMA threads = 0; PRAGMA soft_heap_limit = 0; PRAGMA legacy_file_format = OFF;",
            options.lock_timeout_ms()
        ),
        "reset migrator session pragmas",
    )
    .await?;
    reset_readback_pragmas(conn, outside_transaction).await?;
    if outside_transaction {
        exec(
            conn,
            "PRAGMA synchronous = FULL",
            "reset migrator synchronous pragma",
        )
        .await?;
    }
    Ok(())
}

/// Best-effort [`reset_session`] on failure paths, where
/// the original migration error is the one to surface.
/// `outside_transaction` must state the connection's
/// actual state (audit8 M1): the transactional failure
/// paths are still inside the run's `BEGIN IMMEDIATE`,
/// and claiming otherwise attempted the
/// outside-transaction-only clears (and `synchronous`)
/// inside it.
async fn reset_session_quietly(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    outside_transaction: bool,
) {
    reset_session_quietly_until(conn, options, outside_transaction, lock_deadline(options)).await;
}

/// [`reset_session_quietly`] bounded by an existing lock
/// deadline, so a failure-path reset under the same
/// contention that failed the migration does not extend
/// the total wait past `lock_timeout`.
async fn reset_session_quietly_until(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    outside_transaction: bool,
    deadline: tokio::time::Instant,
) {
    let result = retry_busy_until(conn, options, deadline, |conn| {
        let options = options.clone();
        Box::pin(async move { reset_session(conn, &options, outside_transaction).await })
    })
    .await;
    if let Err(error) = result {
        tracing::warn!(%error, "sqlite migrator session reset after failure failed");
    }
}

/// Double-quotes a SQLite identifier from database metadata
/// (attached-database / temp-object names).
fn quote_sqlite_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

async fn insert_record(
    conn: &mut SqliteConnection,
    migration: &Migration,
    options: &crate::report::MigratorOptions,
    execution_ms: Option<i64>,
    success: bool,
) -> Result<()> {
    let version = migration.version;
    let name = migration.name.clone();
    let checksum = migration.checksum();
    retry_busy(conn, options, |conn| {
        let name = name.clone();
        let checksum = checksum.clone();
        Box::pin(async move {
            sqlx::query(
                "INSERT INTO main._relora_migrations \
                 (version, name, checksum, execution_ms, success) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(version)
            .bind(name)
            .bind(checksum)
            .bind(execution_ms)
            .bind(i64::from(success))
            .execute(conn)
            .await
            .map_err(|e| Error::database("record migration", e))?;
            Ok(())
        })
    })
    .await
}

pub(super) async fn fetch_applied_sqlite(
    conn: &mut SqliteConnection,
    create: bool,
) -> Result<Vec<AppliedMigration>> {
    if create {
        exec(conn, CREATE_TABLE, "create tracking table").await?;
    } else {
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM main.sqlite_master WHERE type = 'table' AND name = '_relora_migrations'",
        )
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| Error::database("check tracking table", e))?;
        if exists.is_none() {
            return Ok(Vec::new());
        }
    }
    let rows = sqlx::query(
        "SELECT version, name, checksum, applied_at, execution_ms, success \
         FROM main._relora_migrations ORDER BY version ASC",
    )
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| Error::database("fetch applied migrations", e))?;
    rows.iter().map(record_from_row).collect()
}

async fn fetch_record(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    version: i64,
) -> Result<AppliedMigration> {
    let row = retry_busy(conn, options, |conn| {
        Box::pin(async move {
            sqlx::query(
                "SELECT version, name, checksum, applied_at, execution_ms, success \
                 FROM main._relora_migrations WHERE version = ?",
            )
            .bind(version)
            .fetch_one(conn)
            .await
            .map_err(|e| Error::database("fetch migration record", e))
        })
    })
    .await?;
    record_from_row(&row)
}

fn record_from_row(row: &sqlx::sqlite::SqliteRow) -> Result<AppliedMigration> {
    let decode = |e: sqlx::Error| Error::database("decode migration record", e);
    Ok(AppliedMigration {
        version: row.try_get("version").map_err(decode)?,
        name: row.try_get("name").map_err(decode)?,
        checksum: row.try_get("checksum").map_err(decode)?,
        applied_at: row.try_get("applied_at").map_err(decode)?,
        execution_ms: row.try_get("execution_ms").map_err(decode)?,
        success: row.try_get::<i64, _>("success").map_err(decode)? != 0,
    })
}

pub(super) async fn exec(conn: &mut SqliteConnection, sql: &str, operation: &str) -> Result<()> {
    sqlx::raw_sql(AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .map_err(|e| Error::database(operation.to_owned(), e))?;
    Ok(())
}

/// Re-acquires the write lock after a no-transaction
/// migration released it, waiting out contention until
/// `lock_timeout` exactly like the initial acquire
/// (audit11 M1: shared-cache `SQLITE_LOCKED` bypasses
/// `busy_timeout`, so this must retry, not just map).
async fn begin_immediate(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
) -> Result<()> {
    retry_busy(conn, options, |conn| {
        Box::pin(async move { exec(conn, "BEGIN IMMEDIATE", "begin immediate").await })
    })
    .await
}

/// Commits, waiting out lock contention until
/// `lock_timeout`: a `COMMIT` that fails with
/// `SQLITE_LOCKED`/`SQLITE_BUSY` leaves the transaction
/// open, so retrying it is safe (audit11 M1).
pub(super) async fn commit(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    operation: &str,
) -> Result<()> {
    let operation = operation.to_owned();
    retry_busy(conn, options, |conn| {
        let operation = operation.clone();
        Box::pin(async move { exec(conn, "COMMIT", &operation).await })
    })
    .await
}

async fn rollback_to_savepoint(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
    deadline: tokio::time::Instant,
) {
    let rollback = retry_busy_until(conn, options, deadline, |conn| {
        Box::pin(
            async move { exec(conn, "ROLLBACK TO relora_migration", "rollback savepoint").await },
        )
    })
    .await;
    if let Err(error) = rollback {
        tracing::warn!(%error, "sqlite migration savepoint rollback failed");
    }
    let release = retry_busy_until(conn, options, deadline, |conn| {
        Box::pin(async move { exec(conn, "RELEASE relora_migration", "release savepoint").await })
    })
    .await;
    if let Err(error) = release {
        tracing::warn!(%error, "sqlite migration savepoint release failed");
    }
}

pub(super) async fn commit_quietly(
    conn: &mut SqliteConnection,
    options: &crate::report::MigratorOptions,
) {
    if let Err(error) = commit(conn, options, "commit").await {
        tracing::warn!(%error, "sqlite migration commit after failure failed");
        rollback_quietly(conn).await;
    }
}

pub(super) async fn rollback_quietly(conn: &mut SqliteConnection) {
    if let Err(error) = exec(conn, "ROLLBACK", "rollback").await {
        tracing::warn!(%error, "sqlite migration rollback failed");
    }
}

pub(super) async fn close_quietly(conn: SqliteConnection) {
    use sqlx::Connection as _;
    if let Err(error) = conn.close().await {
        tracing::warn!(%error, "closing sqlite migrator connection failed");
    }
}

/// Whether `error` is lock contention a retry loop
/// should wait out until its deadline. An existing
/// [`Error::LockTimeout`] counts (audit12 M2): a
/// sub-step that mapped contention to `LockTimeout`
/// must not short-circuit an outer retry loop whose
/// deadline has not passed — concurrent migrators
/// racing entry reset got an instant
/// `LockTimeout { timeout_ms: 30000 }` that way. Every
/// retry loop checks its own deadline before retrying,
/// so this cannot extend a wait past it.
pub(super) fn is_busy(error: &Error) -> bool {
    match error {
        Error::LockTimeout { .. } => true,
        Error::Database { source, .. } => source
            .as_database_error()
            .and_then(sqlx::error::DatabaseError::code)
            .is_some_and(|code| {
                // SQLITE_BUSY / SQLITE_LOCKED, primary or any
                // extended form (primary byte 5/6).
                code.parse::<i64>()
                    .is_ok_and(|code| matches!(code & 0xff, 5 | 6))
            }),
        _ => false,
    }
}

fn elapsed_ms(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

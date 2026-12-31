//! Session hygiene: foreign-key check, rollback and reset of a
//! connection raw migration SQL may have poisoned.

use sqlx::sqlite::SqliteConnection;

use super::readback::reset_readback_pragmas;
use super::records::exec;
use super::{lock_deadline, retry_busy, retry_busy_until};
use crate::error::{Error, Result};
use crate::migration::Migration;

/// With `sqlite_disable_foreign_keys`, verifies integrity
/// after a migration via `PRAGMA foreign_key_check` (which
/// checks regardless of the enforcement pragma). Scope: the
/// whole `main` database — every table, including ones the
/// migration never touched, so pre-existing violations
/// fail it too; attached databases are not checked. Any
/// violation fails the migration: transactional ones roll
/// back to their savepoint, no-transaction ones stay dirty.
pub(super) async fn check_foreign_keys(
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
pub(in crate::sqlite) async fn rollback_open_transaction(conn: &mut SqliteConnection) {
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
pub(in crate::sqlite) async fn reset_session(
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
pub(super) async fn reset_session_quietly(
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
pub(super) async fn reset_session_quietly_until(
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

//! Pooled-connection reset: undo raw-SQL session state
//! (open transactions, pragmas, attachments, temp objects)
//! before a connection is reused.

/// Whether a reset failure is lock contention
/// (`SQLITE_BUSY`/`SQLITE_LOCKED`): propagated as an
/// error instead of the discard signal (`Ok(false)`),
/// because discarding and reopening under a held
/// shared-cache schema lock just repeats the same
/// failure on the replacement connection until the
/// pool acquire timeout — a hang ending in a cryptic
/// `PoolTimeout` (audit11 M1). Callers retry/defer on
/// this error and surface `LockTimeout` at the busy
/// deadline instead.
fn is_lock_contention(err: &sqlx::Error) -> bool {
    crate::error_map::is_busy_locked(err)
}

/// [`reset_connection`] for the pool hooks: retries lock
/// contention until `wait` elapses, then *defers* —
/// returns `Ok(true)` with the connection possibly
/// unreset — instead of discarding it into the
/// reopen-and-fail-again loop described above. The
/// deferral is safe because no checkout reaches user
/// SQL on a deferred connection: `Database::acquire`
/// re-runs the reset as a gate and surfaces
/// `LockTimeout` at the busy deadline if the lock is
/// still held, and by the time the lock releases the
/// gate reset has completed. (`after_release` passes a
/// zero wait: it runs in the background, and the next
/// checkout's gate is the authoritative reset.)
/// Non-lock failures keep the discard semantics.
pub(super) async fn reset_connection_deferring_lock(
    conn: &mut sqlx::sqlite::SqliteConnection,
    busy_timeout_ms: Option<u64>,
    journal_wal: Option<bool>,
    synchronous_gate: bool,
    wait: std::time::Duration,
) -> std::result::Result<bool, sqlx::Error> {
    let deadline = tokio::time::Instant::now() + wait;
    match reset_connection_until(
        conn,
        busy_timeout_ms,
        journal_wal,
        synchronous_gate,
        deadline,
    )
    .await
    {
        Err(err) if is_lock_contention(&err) => {
            tracing::debug!(
                "sqlite pool reset deferred under lock contention; \
                 checkout gate will retry"
            );
            Ok(true)
        }
        result => result,
    }
}

/// [`reset_connection`] retrying lock contention until
/// `deadline`; the last contention error is returned at
/// expiry so the caller can surface `LockTimeout`.
pub(super) async fn reset_connection_until(
    conn: &mut sqlx::sqlite::SqliteConnection,
    busy_timeout_ms: Option<u64>,
    journal_wal: Option<bool>,
    synchronous_gate: bool,
    deadline: tokio::time::Instant,
) -> std::result::Result<bool, sqlx::Error> {
    let mut backoff = std::time::Duration::from_millis(2);
    loop {
        match reset_connection(conn, busy_timeout_ms, journal_wal, synchronous_gate).await {
            Err(err) if is_lock_contention(&err) => {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(err);
                }
                tokio::time::sleep(backoff.min(deadline - now)).await;
                backoff = (backoff * 2).min(std::time::Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

/// Resets one pooled connection to Relora's baseline state,
/// returning `false` when it cannot be reset and must be
/// discarded instead of reused.
///
/// Raw SQL through the pool can leave behind: an open
/// transaction (`BEGIN` without `COMMIT` — rolled back here,
/// so pool-level raw transaction control never carries across
/// checkouts), changed pragmas (`foreign_keys = OFF`,
/// `case_sensitive_like = OFF`, `defer_foreign_keys = ON`,
/// `query_only = ON`, `ignore_check_constraints = ON`,
/// `writable_schema = ON`, `locking_mode = EXCLUSIVE`,
/// `trusted_schema = OFF`, `reverse_unordered_selects = ON`,
/// `recursive_triggers = ON`, a changed `busy_timeout`,
/// `synchronous`, or `journal_mode`), attached databases,
/// and temp tables/views/triggers. All are undone. The
/// pragma set is the migrator's session baseline in full
/// (audit3 medium): also `count_changes`,
/// `legacy_alter_table`, `temp_store`, `cache_size`,
/// `mmap_size`, `automatic_index`, `full_column_names` /
/// `short_column_names`, `analysis_limit`,
/// `cell_size_check`, `wal_autocheckpoint`,
/// `journal_size_limit` — a raw-SQL change to any of them
/// must not survive into the next checkout any more than
/// `foreign_keys = OFF` may. Audit4 medium added
/// `read_uncommitted` (OFF), `secure_delete` (OFF, the
/// bundled-SQLite default), `cache_spill` (ON),
/// `max_page_count` (4294967294, SQLite's maximum —
/// clamped by builds with a lower cap), `threads` (0),
/// `soft_heap_limit` (0, no limit), and
/// `legacy_file_format` (OFF; no longer a pragma in the
/// bundled SQLite, kept for older versions — an unknown
/// pragma is silently ignored, so resetting it is safe).
///
/// Audit5 re-audited the full bundled `PRAGMA pragma_list`.
/// `checkpoint_fullsync` was a misspelling of
/// `checkpoint_fullfsync` (unknown pragmas are ignored, so
/// it never reset anything); the baseline now also covers
/// `checkpoint_fullfsync` (OFF), `fullfsync` (OFF),
/// `empty_result_callbacks` (OFF), `encoding` (UTF-8 —
/// a no-op once a database's encoding is fixed, so a
/// UTF-16 database is untouched), and
/// `data_store_directory` (cleared; Windows-only), plus
/// `activate_extensions` and the debug-build trace
/// pragmas (`parser_trace`, `sql_trace`, `vdbe_*`) —
/// CEROD/debug-build only, ignored by release builds
/// (audit6 L1: `activate_extensions` was in the
/// migrator's rejection set but missing from this batch,
/// so a foreign SQLite could leave it set across
/// checkouts).
/// Three resets need the current value read back first:
/// `page_size` and `auto_vacuum` are restored to the
/// database's own current value (not a hardcoded one),
/// which neutralizes the session "next" value a later
/// `VACUUM` would otherwise apply without converting the
/// file; `temp_store_directory` / `lock_proxy_file` are
/// cleared only when set (clearing the former
/// unconditionally would invalidate temp storage on every
/// checkout). `default_cache_size` is a persistent header
/// cookie that also sets the session `cache_size`: when
/// it differs from the pristine `-2000` the cookie is
/// cleared (`= 0`, after which it reads back `-2000`) and
/// `cache_size` is re-applied, so the persistent default
/// cannot outlive the checkout either. That clear, the
/// `auto_vacuum` restore on an auto-vacuum database, and
/// `max_page_count` all write or lock, so they run only
/// at the synchronous gate (`synchronous_gate`: the
/// `before_acquire` hook and `from_pool_verified`), not
/// the background `after_release` reset — the
/// `max_page_count` setter reads the database size,
/// taking a shared-cache read lock on `sqlite_master`
/// that races the next checkout's DDL into
/// `SQLITE_LOCKED` (which `busy_timeout` does not cover
/// for shared-cache table locks), and the other two take
/// the write lock. The gate still guarantees no checkout
/// is handed a poisoned value. Those two writes are
/// best-effort: on a read-only database they cannot
/// succeed (and discarding the connection would loop —
/// every replacement hits the same file), but the session
/// baseline still holds and neither poison can take
/// persistent effect through a read-only connection
/// (`VACUUM` and cookie writes fail there too); the next
/// checkout retries.
///
/// Two pragmas no reset can undo, documented rather than
/// pretended away: `hard_heap_limit` is process-global
/// and the pragma can only lower it, never raise or
/// deactivate it (only the C API can), and
/// `schema_version` is a persistent header cookie whose
/// original value a reset cannot know. Raw SQL setting
/// either is a process/database-wide act, not session
/// state; migrations are rejected for both pre-execution
/// (`Error::SessionPragma` in `relora-migrate`).
/// `busy_timeout_ms` is `None` only on the
/// `from_pool_verified` path, where the foreign pool owns
/// the timeout; `Some(0)` is a real configured value
/// (fail immediately) and is restored like any other —
/// 0 must not double as the leave-untouched sentinel
/// (audit2 H3). `journal_wal` likewise: `Some(true)`
/// restores WAL, `Some(false)` restores DELETE (a raw
/// `journal_mode = WAL` does not stick on a `wal = false`
/// pool), and `None` leaves the mode alone (in-memory,
/// read-only/immutable, and foreign pools). A journal mode
/// that cannot be restored — SQLite refuses the switch
/// while other connections hold the database — discards
/// the connection instead of reusing it in the wrong mode;
/// discarding pooled connections one by one eventually
/// leaves a single connection that can switch.
pub(super) async fn reset_connection(
    conn: &mut sqlx::sqlite::SqliteConnection,
    busy_timeout_ms: Option<u64>,
    journal_wal: Option<bool>,
    synchronous_gate: bool,
) -> std::result::Result<bool, sqlx::Error> {
    // Roll back a transaction raw SQL left open. `ROLLBACK`
    // errors when no transaction is active; that specific
    // failure is expected and ignored — the pragma batch
    // below is the real health check (and `foreign_keys` is
    // a no-op inside a transaction, so the rollback must
    // happen first for the reset to mean anything).
    let _ = sqlx::raw_sql("ROLLBACK").execute(&mut *conn).await;
    // Detach databases raw SQL attached (never main/temp).
    let attached: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM pragma_database_list WHERE name NOT IN ('main', 'temp')",
    )
    .fetch_all(&mut *conn)
    .await?;
    for name in attached {
        let sql = format!("DETACH DATABASE {}", quote_sqlite_ident(&name));
        if let Err(err) = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&mut *conn)
            .await
        {
            return if is_lock_contention(&err) {
                Err(err)
            } else {
                Ok(false)
            };
        }
    }
    // Drop temp objects raw SQL created; they are
    // connection-local and would shadow real tables.
    let temp_objects: Vec<(String, String)> =
        // The underscore is escaped: unescaped, `sqlite_%`
        // also matches user temp objects like `sqliteXshadow`
        // (`_` is a one-character wildcard), which would then
        // survive the reset and shadow real tables (audit2 H3).
        sqlx::query_as(
            "SELECT type, name FROM sqlite_temp_master WHERE name NOT LIKE 'sqlite\\_%' ESCAPE '\\'",
        )
            .fetch_all(&mut *conn)
            .await?;
    for (kind, name) in temp_objects {
        let keyword = match kind.as_str() {
            "table" => "TABLE",
            "view" => "VIEW",
            "trigger" => "TRIGGER",
            "index" => "INDEX",
            _ => continue,
        };
        let sql = format!(
            "DROP {keyword} IF EXISTS temp.{}",
            quote_sqlite_ident(&name)
        );
        if let Err(err) = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&mut *conn)
            .await
        {
            return if is_lock_contention(&err) {
                Err(err)
            } else {
                Ok(false)
            };
        }
    }
    let mut pragmas = String::from(
        "PRAGMA foreign_keys = ON; PRAGMA case_sensitive_like = ON; PRAGMA defer_foreign_keys = OFF; PRAGMA query_only = OFF; PRAGMA ignore_check_constraints = OFF; PRAGMA writable_schema = OFF; PRAGMA locking_mode = NORMAL; PRAGMA trusted_schema = ON; PRAGMA reverse_unordered_selects = OFF; PRAGMA recursive_triggers = OFF; PRAGMA synchronous = FULL; PRAGMA count_changes = OFF; PRAGMA legacy_alter_table = OFF; PRAGMA temp_store = DEFAULT; PRAGMA cache_size = -2000; PRAGMA mmap_size = 0; PRAGMA automatic_index = ON; PRAGMA full_column_names = OFF; PRAGMA short_column_names = ON; PRAGMA analysis_limit = 0; PRAGMA cell_size_check = OFF; PRAGMA wal_autocheckpoint = 1000; PRAGMA journal_size_limit = -1; PRAGMA checkpoint_fullfsync = OFF; PRAGMA fullfsync = OFF; PRAGMA empty_result_callbacks = OFF; PRAGMA encoding = 'UTF-8'; PRAGMA data_store_directory = ''; PRAGMA activate_extensions = OFF; PRAGMA parser_trace = OFF; PRAGMA sql_trace = OFF; PRAGMA vdbe_addoptrace = OFF; PRAGMA vdbe_debug = OFF; PRAGMA vdbe_eqp = OFF; PRAGMA vdbe_listing = OFF; PRAGMA vdbe_trace = OFF; PRAGMA read_uncommitted = OFF; PRAGMA secure_delete = OFF; PRAGMA cache_spill = ON; PRAGMA threads = 0; PRAGMA soft_heap_limit = 0; PRAGMA legacy_file_format = OFF;",
    );
    if synchronous_gate {
        pragmas.push_str(" PRAGMA max_page_count = 4294967294;");
    }
    if let Some(busy_timeout_ms) = busy_timeout_ms {
        use std::fmt::Write as _;
        let _ = write!(pragmas, " PRAGMA busy_timeout = {busy_timeout_ms};");
    }
    if let Some(wal) = journal_wal {
        pragmas.push_str(if wal {
            " PRAGMA journal_mode = WAL;"
        } else {
            " PRAGMA journal_mode = DELETE;"
        });
    }
    if let Err(err) = sqlx::raw_sql(sqlx::AssertSqlSafe(pragmas.as_str()))
        .execute(&mut *conn)
        .await
    {
        return if is_lock_contention(&err) {
            Err(err)
        } else {
            Ok(false)
        };
    }
    // Audit5 conditional resets (see the doc comment):
    // values that must be read back before they can be
    // restored, or cleared only when set.
    if !reset_readback_pragmas(conn, synchronous_gate).await? {
        return Ok(false);
    }
    if let Some(wal) = journal_wal {
        // `PRAGMA journal_mode = X` silently keeps the old
        // mode when other connections hold the database;
        // verify instead of assuming the switch happened.
        let mode: Option<String> = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_optional(&mut *conn)
            .await?;
        let expected = if wal { "wal" } else { "delete" };
        if mode.as_deref() != Some(expected) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The audit5 read-back resets for [`reset_connection`]:
/// `page_size` restored to the database's current value,
/// `temp_store_directory` / `lock_proxy_file` cleared
/// when set, and — only at the synchronous gate, where
/// the write lock they take cannot race a checkout —
/// `auto_vacuum` restored to its current value and a
/// non-pristine `default_cache_size` cookie cleared.
/// Returns `false` when the connection must be discarded.
async fn reset_readback_pragmas(
    conn: &mut sqlx::sqlite::SqliteConnection,
    synchronous_gate: bool,
) -> std::result::Result<bool, sqlx::Error> {
    // `page_size`: setting it only records the session
    // "next" page size a later VACUUM would apply;
    // restoring the current size neutralizes a raw change
    // without converting the file.
    let page_size: Option<i64> = sqlx::query_scalar("PRAGMA page_size")
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(page_size) =
        page_size.filter(|size| (512..=65_536).contains(size) && size.count_ones() == 1)
    {
        let sql = format!("PRAGMA page_size = {page_size}");
        if let Err(err) = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&mut *conn)
            .await
        {
            return if is_lock_contention(&err) {
                Err(err)
            } else {
                Ok(false)
            };
        }
    }
    // Process-global / per-file text pragmas: cleared
    // only when set — clearing `temp_store_directory`
    // unconditionally would invalidate temp storage on
    // every checkout, and both read back as no row (or
    // NULL) when unset. `lock_proxy_file` exists only on
    // locking-style builds (macOS); elsewhere the query
    // returns no row and this is a no-op. Audit8 M1
    // (the migrator's in-transaction clear failing when
    // a second connection set the process-global value
    // mid-run) does not apply here: this reset always
    // runs after the `ROLLBACK` above, outside any
    // transaction, where the clear is legal, and a
    // clear that still fails discards the connection
    // instead of failing a checkout. The same holds
    // for `data_store_directory` in the batch above
    // (Windows-only, process-global, outside a
    // transaction here).
    for pragma in ["temp_store_directory", "lock_proxy_file"] {
        let value: Option<Option<String>> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("PRAGMA {pragma}")))
                .fetch_optional(&mut *conn)
                .await?;
        if value.flatten().is_some_and(|text| !text.is_empty()) {
            let sql = format!("PRAGMA {pragma} = ''");
            if let Err(err) = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
                .execute(&mut *conn)
                .await
            {
                return if is_lock_contention(&err) {
                    Err(err)
                } else {
                    Ok(false)
                };
            }
        }
    }
    if !synchronous_gate {
        return Ok(true);
    }
    // `auto_vacuum`: like `page_size`, restore the
    // database's own mode so a raw change cannot convert
    // the file at the next VACUUM. On an auto-vacuum
    // database the setter rewrites the header meta, so
    // this is gate-only and best-effort (read-only
    // databases cannot accept it; see the doc comment).
    let auto_vacuum: Option<i64> = sqlx::query_scalar("PRAGMA auto_vacuum")
        .fetch_optional(&mut *conn)
        .await?;
    if let Some(auto_vacuum) = auto_vacuum.filter(|mode| (0..=2).contains(mode)) {
        let sql = format!("PRAGMA auto_vacuum = {auto_vacuum}");
        let _ = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&mut *conn)
            .await;
    }
    // `default_cache_size`: clear a non-pristine
    // persistent cookie (`= 0` reads back as the -2000
    // default), then re-apply the session `cache_size`
    // the clear resets to 0. Gate-only and best-effort
    // for the same write-lock / read-only reasons.
    let default_cache_size: Option<i64> = sqlx::query_scalar("PRAGMA default_cache_size")
        .fetch_optional(&mut *conn)
        .await?;
    if default_cache_size.is_some_and(|size| size != -2000) {
        let _ = sqlx::raw_sql("PRAGMA default_cache_size = 0")
            .execute(&mut *conn)
            .await;
        if let Err(err) = sqlx::raw_sql("PRAGMA cache_size = -2000")
            .execute(&mut *conn)
            .await
        {
            return if is_lock_contention(&err) {
                Err(err)
            } else {
                Ok(false)
            };
        }
    }
    Ok(true)
}

/// Double-quotes a SQLite identifier from database metadata
/// (attached-database / temp-object names), escaping embedded
/// quotes. These names come from the connection's own state,
/// never from caller input, but they are quoted regardless.
fn quote_sqlite_ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

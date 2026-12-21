use relora_core::{AssertSqlSafe, Error};

use super::url::UrlMode;

use super::*;

fn temp_path(name: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "relora-sqlite-db-test-{}-{n}-{name}",
        std::process::id()
    ))
}

#[test]
fn url_normalization_and_facts() {
    assert_eq!(normalize_url("app.db"), "sqlite:app.db");
    assert_eq!(normalize_url("sqlite:app.db"), "sqlite:app.db");
    assert_eq!(normalize_url("SQLITE:app.db"), "sqlite:app.db");
    assert_eq!(normalize_url("Sqlite://app.db"), "sqlite://app.db");
    let facts = |url: &str| UrlFacts::parse(&normalize_url(url)).unwrap();
    assert!(facts("sqlite::memory:").in_memory());
    assert!(facts("sqlite:file:x?mode=memory&cache=shared").in_memory());
    assert!(facts("sqlite://?mode=memory").in_memory());
    assert!(!facts("sqlite:app.db").in_memory());
    // M4: substrings in filenames are not parameters.
    assert!(!facts("sqlite:mode=memory.db").in_memory());
    assert!(!facts("sqlite:x:memory:.db").in_memory());
    assert!(!facts("sqlite:cache=private.db").cache_private);
    assert!(facts("sqlite::memory:?cache=private").cache_private);
    assert_eq!(facts("sqlite:app.db?mode=ro").mode, Some(UrlMode::ReadOnly));
    // Ambiguous or empty URLs are config errors.
    assert!(UrlFacts::parse("sqlite:app.db?mode=ro&mode=rwc").is_err());
    assert!(UrlFacts::parse("sqlite:app.db?cache=shared&cache=private").is_err());
    assert!(UrlFacts::parse("sqlite:").is_err());
    assert!(UrlFacts::parse("sqlite:app.db?mode=bogus").is_err());
    // Audit2 H2: every `:memory:` spelling sqlx/SQLite
    // would decode to an in-memory database is recognized,
    // and percent-encoded parameter values cannot smuggle
    // `cache=private` past the check.
    for url in [
        "sqlite:file::memory:",
        "sqlite:FILE::memory:?cache=shared",
        "sqlite:%3Amemory%3A",
        "sqlite:file:%3Amemory%3A",
        "sqlite:%66ile%3A%3Amemory%3A",
    ] {
        assert!(facts(url).in_memory(), "{url}");
        assert!(facts(url).filename_memory, "{url}");
    }
    assert!(facts("sqlite::memory:?cache=%70rivate").cache_private);
    assert!(facts("sqlite:file:x?mode=%6Demory").in_memory());
    assert!(!facts("sqlite:file:app.db").in_memory());
    // An empty filename (bare `file:`) is a per-connection
    // temporary database: rejected like `sqlite:`.
    assert!(UrlFacts::parse("sqlite:file:").is_err());
    assert!(UrlFacts::parse("sqlite:file:?cache=shared").is_err());
    // Audit2 low: duplicate/contradictory immutable and
    // mode-vs-memory-filename are config errors.
    assert!(UrlFacts::parse("sqlite:app.db?immutable=true&immutable=false").is_err());
    assert!(UrlFacts::parse("sqlite:app.db?immutable=bogus").is_err());
    assert!(UrlFacts::parse("sqlite:app.db?cache=bogus").is_err());
    assert!(UrlFacts::parse("sqlite:app.db?mode=rwc&immutable=true").is_err());
    assert!(UrlFacts::parse("sqlite:app.db?mode=memory&immutable=1").is_err());
    assert!(UrlFacts::parse("sqlite::memory:?immutable=true").is_err());
    assert!(UrlFacts::parse("sqlite::memory:?mode=ro").is_err());
    assert!(UrlFacts::parse("sqlite:app.db?mode=ro&immutable=true").is_ok());
    assert!(UrlFacts::parse("sqlite:app.db?mode=rwc&immutable=false").is_ok());
    // Audit4 medium: `?vfs=` is rejected — sqlx would hand
    // it to SQLite (`vfs=unix-none` disables locking), so it
    // must not pass through, however the key is encoded and
    // whatever the value (including empty).
    for url in [
        "sqlite:app.db?vfs=unix-none",
        "sqlite:app.db?vfs=unix",
        "sqlite:app.db?vfs=",
        "sqlite:app.db?%76fs=unix-none",
        "sqlite:app.db?mode=ro&vfs=unix-none",
        "sqlite::memory:?vfs=unix-none",
        "app.db?vfs=unix-none",
    ] {
        assert!(
            matches!(
                UrlFacts::parse(&normalize_url(url)),
                Err(Error::InvalidConfig { .. })
            ),
            "{url}"
        );
    }
    // Audit3 HIGH: a percent-encoded `?` in a `file:`
    // filename embeds URI parameters SQLite would honor
    // over the outer parameters/options (private-cache,
    // mode, immutable, nolock/vfs, unknown names alike) —
    // every spelling is rejected, however the `file:`
    // scheme itself is encoded or cased, and whether or
    // not outer parameters are also present.
    for url in [
        "sqlite:file:app.db%3Fmode%3Drwc",
        "sqlite:file:app.db%3fmode%3drwc",
        "sqlite:FILE:app.db%3Fmode%3Drw",
        "sqlite:%66ile%3Aapp.db%3Fmode%3Dro",
        "sqlite:file%3Aapp.db%3Fimmutable%3D1",
        "sqlite:file::memory:%3Fcache%3Dprivate",
        "sqlite:file:x%3Fmode%3Dmemory%26cache%3Dprivate",
        "sqlite:file:app.db%3Fnolock%3D1",
        "sqlite:file:app.db%3Fvfs%3Dunix-none",
        "sqlite:file:app.db%3Fbogus%3D1",
        "sqlite:file:app.db%3F",
        "sqlite:file:app.db%3Fmode=rwc",
        "sqlite:file:app.db%3Fmode%3Drwc?mode=ro",
        "sqlite://file:app.db%3Fcache%3Dprivate",
        "file:app.db%3Fmode%3Drwc",
    ] {
        assert!(
            matches!(
                UrlFacts::parse(&normalize_url(url)),
                Err(Error::InvalidConfig { .. })
            ),
            "{url}"
        );
    }
    // A decoded `?` outside a `file:` URI is a literal
    // filename character, and a double-encoded `%253F`
    // decodes once to a literal `%3F` in the URI path:
    // both stay allowed, as do ordinary `file:` names and
    // parameters after a literal `?`.
    for url in [
        "sqlite:app%3Fmode%3Dro.db",
        "sqlite:./file:app%3Fmode%3Drwc.db",
        "sqlite:file:app%253Fmode%253Dro.db",
        "sqlite:file:app.db?mode=ro",
        "sqlite:file::memory:?cache=shared",
    ] {
        assert!(UrlFacts::parse(&normalize_url(url)).is_ok(), "{url}");
    }
}

#[tokio::test]
async fn in_memory_connect_and_pragmas() {
    let db = Database::in_memory().await.unwrap();
    let fk = db
        .raw_fetch_scalar_i64(AssertSqlSafe("PRAGMA foreign_keys"), vec![])
        .await
        .unwrap();
    assert_eq!(fk, Some(1));
    // case_sensitive_like is write-only as a PRAGMA;
    // verify behaviorally: LIKE must not fold case.
    let like = db
        .raw_fetch_scalar_i64(AssertSqlSafe("SELECT 'A' LIKE 'a'"), vec![])
        .await
        .unwrap();
    assert_eq!(like, Some(0));
    db.close().await;
    // Close is idempotent.
    db.close().await;
    assert!(db.is_closed());
}

/// H1 regression: `?mode=ro`/`rw` on a missing file fails
/// and creates nothing, despite the default
/// `create_if_missing = true`; `mode=rwc` creates.
#[tokio::test]
async fn url_mode_governs_creation() {
    for mode in ["ro", "rw"] {
        let path = temp_path(&format!("missing-{mode}.db"));
        let _ = std::fs::remove_file(&path);
        let url = format!("sqlite:{}?mode={mode}", path.display());
        let err = Database::connect(&url).await.unwrap_err();
        assert!(!path.exists(), "mode={mode} created {path:?}: {err:?}");
    }
    let path = temp_path("created-rwc.db");
    let _ = std::fs::remove_file(&path);
    let url = format!("sqlite:{}?mode=rwc", path.display());
    let db = Database::connect(&url).await.unwrap();
    assert!(path.exists());
    db.raw_execute(AssertSqlSafe("CREATE TABLE t (id INTEGER)"), vec![])
        .await
        .unwrap();
    db.close().await;
    // mode=ro on the existing file reads but cannot write,
    // and agreeing read_only=true options are accepted.
    let url = format!("sqlite:{}?mode=ro", path.display());
    let db = Database::connect_with(
        &url,
        DatabaseOptions {
            read_only: true,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(
        db.raw_execute(AssertSqlSafe("INSERT INTO t VALUES (1)"), vec![])
            .await
            .is_err()
    );
    db.close().await;
    // Contradicting options are config errors.
    let url = format!("sqlite:{}?mode=rwc", path.display());
    let err = Database::connect_with(
        &url,
        DatabaseOptions {
            read_only: true,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::InvalidConfig { .. }), "{err:?}");
    let _ = std::fs::remove_file(&path);
}

/// M4 regression: private-cache in-memory URLs are
/// rejected instead of giving each pooled connection a
/// different empty database.
#[tokio::test]
async fn private_cache_memory_rejected() {
    for url in [
        "sqlite::memory:?cache=private",
        "sqlite:file:x?mode=memory&cache=private",
        "sqlite://?mode=memory&cache=private",
        // Audit2 H2 spellings of the same thing.
        "sqlite:file::memory:?cache=private",
        "sqlite:%3Amemory%3A?cache=private",
        "sqlite:file:%3Amemory%3A?cache=private",
        "sqlite:file:x?mode=%6Demory&cache=private",
        // Audit3 HIGH: embedded URI parameters in the
        // decoded `file:` filename.
        "sqlite:file::memory:%3Fcache%3Dprivate",
        "sqlite:file:x%3Fmode%3Dmemory%26cache%3Dprivate",
    ] {
        let err = Database::connect(url).await.unwrap_err();
        assert!(matches!(err, Error::InvalidConfig { .. }), "{url}: {err:?}");
    }
    // Shared cache (explicit or default) works.
    let db = Database::connect("sqlite::memory:?cache=shared")
        .await
        .unwrap();
    db.close().await;
}

/// Audit3 HIGH regression: embedded `file:` URI parameters
/// cannot override a declared read-only mode — the URL is
/// rejected as config and the missing file is not created,
/// with outer `mode=ro`, with read-only options, and bare.
#[tokio::test]
async fn embedded_file_uri_params_cannot_override_read_only() {
    let path = temp_path("embedded-rwc.db");
    let _ = std::fs::remove_file(&path);
    let embedded = format!("sqlite:file:{}%3Fmode%3Drwc", path.display());
    for url in [embedded.clone(), format!("{embedded}?mode=ro")] {
        let err = Database::connect_with(
            &url,
            DatabaseOptions {
                read_only: true,
                create_if_missing: false,
                ..DatabaseOptions::default()
            },
        )
        .await
        .unwrap_err();
        assert!(matches!(err, Error::InvalidConfig { .. }), "{url}: {err:?}");
        assert!(!path.exists(), "{url} created {path:?}");
    }
}

/// H2 regression: with one pooled connection, raw SQL
/// state changes (pragmas, open transaction, ATTACH, temp
/// objects) never survive into the next checkout.
#[tokio::test]
async fn pool_reset_restores_connection_state() {
    let db = Database::connect_with(
        "sqlite::memory:",
        DatabaseOptions {
            max_connections: 1,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    let exec = |sql: &'static str| {
        let db = db.clone();
        async move { db.raw_execute(AssertSqlSafe(sql), vec![]).await }
    };
    let scalar = |sql: &'static str| {
        let db = db.clone();
        async move { db.raw_fetch_scalar_i64(AssertSqlSafe(sql), vec![]).await }
    };
    exec("CREATE TABLE t (id INTEGER PRIMARY KEY)")
        .await
        .unwrap();
    // foreign_keys / case_sensitive_like turned off raw.
    exec("PRAGMA foreign_keys = OFF").await.unwrap();
    assert_eq!(scalar("PRAGMA foreign_keys").await.unwrap(), Some(1));
    exec("PRAGMA case_sensitive_like = OFF").await.unwrap();
    assert_eq!(scalar("SELECT 'A' LIKE 'a'").await.unwrap(), Some(0));
    // defer_foreign_keys / query_only / ignore checks.
    exec("PRAGMA defer_foreign_keys = ON").await.unwrap();
    assert_eq!(scalar("PRAGMA defer_foreign_keys").await.unwrap(), Some(0));
    exec("PRAGMA query_only = ON").await.unwrap();
    exec("INSERT INTO t VALUES (1)").await.unwrap();
    // A transaction left open on a returned connection is
    // rolled back: uncommitted work does not persist.
    {
        let mut conn = db.pool().acquire().await.unwrap();
        sqlx::raw_sql("BEGIN; INSERT INTO t VALUES (2)")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
    }
    assert_eq!(scalar("SELECT COUNT(*) FROM t").await.unwrap(), Some(1));
    // Raw BEGIN through the pool executor likewise does
    // not carry into the next checkout.
    exec("BEGIN").await.unwrap();
    let tx = db.begin_with(crate::TxOptions::immediate()).await.unwrap();
    tx.raw_execute(AssertSqlSafe("INSERT INTO t VALUES (3)"), vec![])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(scalar("SELECT COUNT(*) FROM t").await.unwrap(), Some(2));
    // ATTACH and temp objects are undone.
    exec("ATTACH DATABASE ':memory:' AS aux").await.unwrap();
    assert_eq!(
        scalar("SELECT COUNT(*) FROM pragma_database_list")
            .await
            .unwrap(),
        Some(2) // main + temp only
    );
    exec("CREATE TEMP TABLE shadow (id INTEGER)").await.unwrap();
    assert_eq!(
        scalar("SELECT COUNT(*) FROM sqlite_temp_master")
            .await
            .unwrap(),
        Some(0)
    );
    // Audit2 H3: `sqliteXshadow` is a user temp table, not
    // an internal `sqlite_` object — the reset's LIKE must
    // not let it survive (`_` is a wildcard unescaped).
    exec("CREATE TEMP TABLE sqliteXshadow (id INTEGER)")
        .await
        .unwrap();
    assert_eq!(
        scalar("SELECT COUNT(*) FROM sqlite_temp_master")
            .await
            .unwrap(),
        Some(0)
    );
    // Audit2 H3: the remaining session pragmas reset too.
    exec("PRAGMA locking_mode = EXCLUSIVE").await.unwrap();
    let rows = db
        .raw_fetch_rows(AssertSqlSafe("PRAGMA locking_mode"), vec![])
        .await
        .unwrap();
    assert_eq!(
        rows[0].columns()[0].1,
        relora_core::Value::Text("normal".to_owned())
    );
    exec("PRAGMA trusted_schema = OFF").await.unwrap();
    assert_eq!(scalar("PRAGMA trusted_schema").await.unwrap(), Some(1));
    exec("PRAGMA reverse_unordered_selects = ON").await.unwrap();
    assert_eq!(
        scalar("PRAGMA reverse_unordered_selects").await.unwrap(),
        Some(0)
    );
    exec("PRAGMA recursive_triggers = ON").await.unwrap();
    assert_eq!(scalar("PRAGMA recursive_triggers").await.unwrap(), Some(0));
    db.close().await;
}

/// Audit3 medium: pool reset restores the rest of the
/// migrator session baseline — none of these raw pragma
/// changes may survive into the next checkout.
#[tokio::test]
async fn pool_reset_restores_baseline_pragmas() {
    let db = Database::connect_with(
        "sqlite::memory:",
        DatabaseOptions {
            max_connections: 1,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    let exec = |sql: &'static str| {
        let db = db.clone();
        async move { db.raw_execute(AssertSqlSafe(sql), vec![]).await }
    };
    let scalar = |sql: &'static str| {
        let db = db.clone();
        async move { db.raw_fetch_scalar_i64(AssertSqlSafe(sql), vec![]).await }
    };
    // Audit3 medium: the rest of the migrator session
    // baseline resets too — none of these raw changes may
    // survive into the next checkout.
    for (set, query, expected) in [
        ("PRAGMA count_changes = ON", "PRAGMA count_changes", 0),
        (
            "PRAGMA legacy_alter_table = ON",
            "PRAGMA legacy_alter_table",
            0,
        ),
        ("PRAGMA temp_store = MEMORY", "PRAGMA temp_store", 0),
        ("PRAGMA cache_size = 123", "PRAGMA cache_size", -2000),
        ("PRAGMA automatic_index = OFF", "PRAGMA automatic_index", 1),
        (
            "PRAGMA full_column_names = ON",
            "PRAGMA full_column_names",
            0,
        ),
        (
            "PRAGMA short_column_names = OFF",
            "PRAGMA short_column_names",
            1,
        ),
        ("PRAGMA analysis_limit = 100", "PRAGMA analysis_limit", 0),
        ("PRAGMA cell_size_check = ON", "PRAGMA cell_size_check", 0),
        (
            "PRAGMA wal_autocheckpoint = 7",
            "PRAGMA wal_autocheckpoint",
            1000,
        ),
        (
            "PRAGMA journal_size_limit = 12345",
            "PRAGMA journal_size_limit",
            -1,
        ),
        // Audit4 medium: the completed session set.
        ("PRAGMA read_uncommitted = ON", "PRAGMA read_uncommitted", 0),
        ("PRAGMA secure_delete = FAST", "PRAGMA secure_delete", 0),
        (
            "PRAGMA max_page_count = 10",
            "PRAGMA max_page_count",
            4_294_967_294,
        ),
        ("PRAGMA threads = 4", "PRAGMA threads", 0),
        (
            "PRAGMA soft_heap_limit = 67108864",
            "PRAGMA soft_heap_limit",
            0,
        ),
        // Audit5: the real `checkpoint_fullfsync`
        // spelling (the old `checkpoint_fullsync` named no
        // pragma and reset nothing), `fullfsync`, and
        // `empty_result_callbacks` — each reads back its
        // actual baseline value.
        (
            "PRAGMA checkpoint_fullfsync = ON",
            "PRAGMA checkpoint_fullfsync",
            0,
        ),
        ("PRAGMA fullfsync = ON", "PRAGMA fullfsync", 0),
        (
            "PRAGMA empty_result_callbacks = ON",
            "PRAGMA empty_result_callbacks",
            0,
        ),
    ] {
        exec(set).await.unwrap();
        assert_eq!(scalar(query).await.unwrap(), Some(expected), "{set}");
    }
    // Audit4 medium: `cache_spill = ON` restores the
    // default spill threshold (a positive page count, not
    // the `OFF` 0). `legacy_file_format` no longer exists
    // in the bundled SQLite (audit5), so it reads back no
    // row; the reset still sets it OFF for older SQLite
    // versions, where an unknown pragma is ignored.
    exec("PRAGMA cache_spill = OFF").await.unwrap();
    let spill = scalar("PRAGMA cache_spill").await.unwrap();
    assert!(matches!(spill, Some(n) if n > 0), "cache_spill: {spill:?}");
    exec("PRAGMA legacy_file_format = ON").await.unwrap();
    assert_eq!(scalar("PRAGMA legacy_file_format").await.unwrap(), None);
    assert_eq!(scalar("PRAGMA foreign_keys").await.unwrap(), Some(1));
    db.close().await;
}

/// Audit5: pool reset covers the rest of the bundled
/// pragma list — the `default_cache_size` persistent
/// cookie, `page_size` / `auto_vacuum` session "next"
/// values, `encoding`, and the process-global
/// `temp_store_directory`.
#[tokio::test]
async fn pool_reset_restores_audit5_pragmas() {
    let db = Database::connect_with(
        "sqlite::memory:",
        DatabaseOptions {
            max_connections: 1,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    let exec = |sql: &'static str| {
        let db = db.clone();
        async move { db.raw_execute(AssertSqlSafe(sql), vec![]).await }
    };
    let scalar = |sql: &'static str| {
        let db = db.clone();
        async move { db.raw_fetch_scalar_i64(AssertSqlSafe(sql), vec![]).await }
    };
    // `mmap_size` returns no row where mmap is
    // unavailable (including in-memory databases), so
    // there is no actual value to assert here; the reset
    // batch still carries it back to 0.
    exec("PRAGMA mmap_size = 268435456").await.unwrap();
    let mmap = scalar("PRAGMA mmap_size").await.unwrap();
    assert!(matches!(mmap, None | Some(0)), "mmap_size: {mmap:?}");
    // Audit5: `default_cache_size` is a persistent header
    // cookie that also sets the session `cache_size`; the
    // reset clears the cookie (reads back the pristine
    // -2000) and re-applies the session baseline.
    exec("PRAGMA default_cache_size = 123").await.unwrap();
    assert_eq!(
        scalar("PRAGMA default_cache_size").await.unwrap(),
        Some(-2000)
    );
    assert_eq!(scalar("PRAGMA cache_size").await.unwrap(), Some(-2000));
    // Audit5: `page_size` / `auto_vacuum` raw changes
    // record session "next" values; the reset restores
    // the database's own current values, so a later
    // VACUUM does not convert the file.
    exec("PRAGMA page_size = 8192").await.unwrap();
    exec("PRAGMA auto_vacuum = FULL").await.unwrap();
    exec("VACUUM").await.unwrap();
    assert_eq!(scalar("PRAGMA page_size").await.unwrap(), Some(4096));
    assert_eq!(scalar("PRAGMA auto_vacuum").await.unwrap(), Some(0));
    // Audit5: `encoding` resets to UTF-8 (this database
    // was never created in another encoding), and the
    // process-global `temp_store_directory` is cleared
    // (reads back as no row).
    exec("PRAGMA encoding = 'UTF-16le'").await.unwrap();
    let rows = db
        .raw_fetch_rows(AssertSqlSafe("PRAGMA encoding"), vec![])
        .await
        .unwrap();
    assert_eq!(
        rows[0].columns()[0].1,
        relora_core::Value::Text("UTF-8".to_owned())
    );
    exec("PRAGMA temp_store_directory = '.'").await.unwrap();
    let rows = db
        .raw_fetch_rows(AssertSqlSafe("PRAGMA temp_store_directory"), vec![])
        .await
        .unwrap();
    assert!(
        rows.is_empty() || rows[0].columns()[0].1 == relora_core::Value::Null,
        "temp_store_directory not cleared: {rows:?}"
    );
    db.close().await;
}

/// Audit5: the gate's header-writing resets
/// (`auto_vacuum` restore, `default_cache_size` cookie
/// clear) are best-effort on a read-only database —
/// checkouts still work with the session baseline instead
/// of discarding connections in a loop.
#[tokio::test]
async fn pool_reset_read_only_auto_vacuum_database() {
    let path = temp_path("audit5-ro.db");
    let _ = std::fs::remove_file(&path);
    let db = Database::connect_path(
        &path,
        DatabaseOptions {
            max_connections: 1,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    db.raw_execute(
        AssertSqlSafe(
            "PRAGMA auto_vacuum = FULL; CREATE TABLE t (id INTEGER); \
             INSERT INTO t VALUES (1); VACUUM; \
             PRAGMA default_cache_size = 123",
        ),
        vec![],
    )
    .await
    .unwrap();
    db.close().await;

    let db = Database::connect_path(
        &path,
        DatabaseOptions {
            max_connections: 1,
            read_only: true,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    for (query, expected) in [
        ("PRAGMA auto_vacuum", 1),
        ("PRAGMA cache_size", -2000),
        ("SELECT COUNT(*) FROM t", 1),
    ] {
        assert_eq!(
            db.raw_fetch_scalar_i64(AssertSqlSafe(query), vec![])
                .await
                .unwrap(),
            Some(expected),
            "{query}"
        );
    }
    db.close().await;
    let _ = std::fs::remove_file(&path);
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// Audit2 H3: a configured `busy_timeout` of zero is a
/// real value the reset restores, not a leave-untouched
/// sentinel a raw `PRAGMA busy_timeout = 9999` survives.
#[tokio::test]
async fn pool_reset_restores_zero_busy_timeout() {
    let db = Database::connect_with(
        "sqlite::memory:",
        DatabaseOptions {
            max_connections: 1,
            busy_timeout: std::time::Duration::ZERO,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    db.raw_execute(AssertSqlSafe("PRAGMA busy_timeout = 9999"), vec![])
        .await
        .unwrap();
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe("PRAGMA busy_timeout"), vec![])
            .await
            .unwrap(),
        Some(0)
    );
    db.close().await;
}

/// Audit2 H3: `wal = false` enforces DELETE journaling —
/// an existing WAL database is switched back, and a raw
/// `journal_mode = WAL` does not stick across checkouts.
#[tokio::test]
async fn wal_false_enforces_delete_journal() {
    let path = temp_path("wal-false.db");
    let _ = std::fs::remove_file(&path);
    let journal_mode = |db: Database| async move {
        let rows = db
            .raw_fetch_rows(AssertSqlSafe("PRAGMA journal_mode"), vec![])
            .await
            .unwrap();
        rows[0].columns()[0].1.clone()
    };
    let db = Database::connect_path(&path, DatabaseOptions::default())
        .await
        .unwrap();
    db.raw_execute(AssertSqlSafe("CREATE TABLE t (id INTEGER)"), vec![])
        .await
        .unwrap();
    assert_eq!(
        journal_mode(db.clone()).await,
        relora_core::Value::Text("wal".to_owned())
    );
    db.close().await;

    let db = Database::connect_path(
        &path,
        DatabaseOptions {
            max_connections: 1,
            wal: false,
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        journal_mode(db.clone()).await,
        relora_core::Value::Text("delete".to_owned())
    );
    db.raw_execute(AssertSqlSafe("PRAGMA journal_mode = WAL"), vec![])
        .await
        .unwrap();
    assert_eq!(
        journal_mode(db.clone()).await,
        relora_core::Value::Text("delete".to_owned())
    );
    db.close().await;
    let _ = std::fs::remove_file(&path);
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}

/// H2: `from_pool_verified` applies and verifies pragmas
/// on a foreign pool built without them.
#[tokio::test]
async fn from_pool_verified_applies_pragmas() {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(false);
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    let db = Database::from_pool_verified(pool).await.unwrap();
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe("PRAGMA foreign_keys"), vec![])
            .await
            .unwrap(),
        Some(1)
    );
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe("SELECT 'A' LIKE 'a'"), vec![])
            .await
            .unwrap(),
        Some(0)
    );
    db.close().await;
}

/// `connect_path` treats `?` in the filename literally.
#[tokio::test]
async fn connect_path_is_literal() {
    let path = temp_path("what?mode=ro.db");
    let _ = std::fs::remove_file(&path);
    let db = Database::connect_path(&path, DatabaseOptions::default())
        .await
        .unwrap();
    assert!(path.exists(), "literal ? path not created: {path:?}");
    db.close().await;
    let _ = std::fs::remove_file(&path);
    let wal = std::path::PathBuf::from(format!("{}-wal", path.display()));
    let shm = std::path::PathBuf::from(format!("{}-shm", path.display()));
    let _ = std::fs::remove_file(wal);
    let _ = std::fs::remove_file(shm);
}

/// Audit2 H2: shared-cache `:memory:` spellings are one
/// database across pooled connections (recognized, so the
/// keepalive is held and the spelling canonicalized to
/// shared cache), not one empty database per connection.
#[tokio::test]
async fn memory_spellings_share_one_database() {
    for url in [
        "sqlite:file::memory:?cache=shared",
        "sqlite:file::memory:",
        "sqlite:%3Amemory%3A",
        "sqlite:file:%3Amemory%3A?cache=shared",
    ] {
        let db = Database::connect_with(
            url,
            DatabaseOptions {
                max_connections: 2,
                ..DatabaseOptions::default()
            },
        )
        .await
        .unwrap();
        // Hold two pooled connections at once: the table
        // created on one must be visible on the other.
        let mut first = db.pool().acquire().await.unwrap();
        let mut second = db.pool().acquire().await.unwrap();
        sqlx::raw_sql("CREATE TABLE t (id INTEGER); INSERT INTO t VALUES (1)")
            .execute(&mut *first)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM t")
            .fetch_one(&mut *second)
            .await
            .unwrap();
        assert_eq!(count, 1, "{url}");
        drop(first);
        drop(second);
        db.close().await;
    }
}

/// Audit2 low: `connect_path(":memory:")` is rejected
/// instead of silently opening an in-memory database.
#[tokio::test]
async fn connect_path_rejects_memory() {
    for path in [":memory:", ""] {
        let err = Database::connect_path(path, DatabaseOptions::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::InvalidConfig { .. }),
            "{path}: {err:?}"
        );
    }
}

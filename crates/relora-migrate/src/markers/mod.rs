//! Migration file markers and SQL text lexing: irreversible and
//! no-transaction markers, executable-SQL detection.
//!
//! Split from `migration` for the file-size standard (audit A3-M1);
//! public items are re-exported from `migration` unchanged.

mod irreversible;
mod lex;
mod pragma;
mod transaction;

pub use irreversible::{
    has_executable_sql, has_no_transaction_marker, irreversible_reason, parse_irreversible_marker,
};
// Without the `sqlite` feature these re-exports are exercised only
// by tests, mirroring the `allow(dead_code)` on their definitions.
#[cfg_attr(not(feature = "sqlite"), allow(unused_imports))]
pub(crate) use pragma::find_session_pragma;
#[cfg_attr(not(feature = "sqlite"), allow(unused_imports))]
pub(crate) use transaction::find_transaction_control;

use crate::error::Error;

/// Trims leading whitespace and UTF-8 BOMs. SQLite skips a
/// BOM before a statement (and between statements), so a
/// scanner that does not would miss `\u{feff}PRAGMA ...`
/// (audit6 M1); Rust's `trim_start` does not treat the BOM
/// as whitespace.
fn trim_sql_start(text: &str) -> &str {
    text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

/// [`trim_sql_start`] on both ends, for marker lines.
fn trim_sql(text: &str) -> &str {
    trim_sql_start(text).trim_end_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

pub(crate) fn marker_error() -> Error {
    Error::InvalidIrreversibleMarker {
        version: 0,
        name: String::new(),
    }
}

#[cfg(test)]
#[path = "tests/property.rs"]
mod property_tests;

#[cfg(test)]
mod transaction_control_tests {
    use super::{
        find_session_pragma, find_transaction_control, has_executable_sql,
        has_no_transaction_marker, parse_irreversible_marker,
    };

    #[test]
    fn detects_transaction_control() {
        for (sql, keyword) in [
            ("CREATE TABLE t (id INTEGER); COMMIT;", "COMMIT"),
            ("begin immediate; CREATE TABLE t (id INTEGER);", "BEGIN"),
            ("ROLLBACK;", "ROLLBACK"),
            ("SAVEPOINT x; SELECT 1; RELEASE x;", "SAVEPOINT"),
            ("SELECT 1; END;", "END"),
            ("VACUUM;", "VACUUM"),
            ("ATTACH DATABASE 'x.db' AS x;", "ATTACH"),
        ] {
            assert_eq!(find_transaction_control(sql, false), Some(keyword), "{sql}");
        }
        // No-transaction migrations may VACUUM/ATTACH but
        // still may not drive transactions themselves.
        assert_eq!(find_transaction_control("VACUUM;", true), None);
        assert_eq!(
            find_transaction_control("BEGIN; VACUUM; COMMIT;", true),
            Some("BEGIN")
        );
        // Audit6: a BOM before the keyword does not hide
        // transaction control (`statement_words` splits on
        // it), at file start or after a semicolon.
        for (sql, keyword) in [
            ("\u{feff}COMMIT;", "COMMIT"),
            ("CREATE TABLE t (id INTEGER); \u{feff}ROLLBACK;", "ROLLBACK"),
            ("\u{feff}begin immediate;", "BEGIN"),
            ("\u{feff}VACUUM;", "VACUUM"),
            ("\u{feff}ATTACH DATABASE 'x.db' AS x;", "ATTACH"),
        ] {
            assert_eq!(find_transaction_control(sql, false), Some(keyword), "{sql}");
        }
        // EXPLAIN transaction control is only listed as
        // bytecode, never executed (unlike a PRAGMA
        // assignment), so it is not flagged.
        assert_eq!(find_transaction_control("EXPLAIN COMMIT;", false), None);
        assert_eq!(
            find_transaction_control("EXPLAIN QUERY PLAN BEGIN;", false),
            None
        );
    }

    #[test]
    fn ignores_literals_comments_and_triggers() {
        for sql in [
            "INSERT INTO t VALUES ('COMMIT; BEGIN');",
            "-- COMMIT\nCREATE TABLE t (id INTEGER); /* ROLLBACK; */",
            "CREATE TABLE \"commit\" (\"begin\" INTEGER);",
            "CREATE TRIGGER trg AFTER INSERT ON t BEGIN \
             UPDATE t SET id = id; DELETE FROM t; END;",
            "CREATE TEMP TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END; \
             CREATE TABLE u (id INTEGER);",
            // Audit3 low: the IF NOT EXISTS forms (plain,
            // TEMP, TEMPORARY, schema-qualified) open a
            // trigger body too — their BEGIN/END and inner
            // statements are not transaction control.
            "CREATE TRIGGER IF NOT EXISTS trg AFTER INSERT ON t BEGIN \
             UPDATE t SET id = id; DELETE FROM t; END;",
            "CREATE TEMP TRIGGER IF NOT EXISTS trg AFTER INSERT ON t \
             BEGIN SELECT 1; END; CREATE TABLE u (id INTEGER);",
            "CREATE TEMPORARY TRIGGER IF NOT EXISTS main.trg AFTER \
             INSERT ON t BEGIN SELECT 1; END;",
            "SELECT CASE WHEN 1 THEN 'x' END;",
            // Audit6: BOM before CREATE TRIGGER still opens
            // (and closes) the trigger body.
            "\u{feff}CREATE TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END;",
        ] {
            assert_eq!(find_transaction_control(sql, false), None, "{sql}");
        }
        // Audit2 H1: SQLite block comments do not nest, so
        // the COMMIT after the first `*/` is executable and
        // must be caught (a nesting scanner blanked it).
        assert_eq!(
            find_transaction_control("/* /* */ COMMIT; -- */", false),
            Some("COMMIT")
        );
        assert_eq!(
            find_transaction_control(
                "CREATE TABLE t (id INTEGER); /* outer /* inner */ ROLLBACK;",
                false
            ),
            Some("ROLLBACK")
        );
        // Control after a trigger body is still caught,
        // including after an IF NOT EXISTS trigger.
        assert_eq!(
            find_transaction_control(
                "CREATE TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END; COMMIT;",
                false
            ),
            Some("COMMIT")
        );
        assert_eq!(
            find_transaction_control(
                "CREATE TRIGGER IF NOT EXISTS trg AFTER INSERT ON t \
                 BEGIN SELECT 1; END; COMMIT;",
                false
            ),
            Some("COMMIT")
        );
        assert_eq!(
            find_session_pragma(
                "CREATE TEMP TRIGGER IF NOT EXISTS trg AFTER INSERT ON t \
                 BEGIN SELECT 1; END; PRAGMA foreign_keys = OFF;"
            ),
            Some("foreign_keys")
        );
        // Audit6: control after a BOM-prefixed trigger body
        // is still caught.
        assert_eq!(
            find_transaction_control(
                "\u{feff}CREATE TRIGGER trg AFTER INSERT ON t BEGIN SELECT 1; END; COMMIT;",
                false
            ),
            Some("COMMIT")
        );
        // Audit4 low: a `;` inside a quoted identifier is
        // not a statement separator — it must neither forge
        // transaction control / a pragma assignment nor hide
        // the real statement after it.
        for sql in [
            "CREATE TABLE \"a;COMMIT\" (id INTEGER);",
            "CREATE TABLE `a;BEGIN` (id INTEGER);",
            "CREATE TABLE [a;ROLLBACK] (id INTEGER);",
            "CREATE TABLE \"x;PRAGMA foreign_keys = OFF\" (id INTEGER);",
        ] {
            assert_eq!(find_transaction_control(sql, false), None, "{sql}");
            assert_eq!(find_session_pragma(sql), None, "{sql}");
        }
        assert_eq!(
            find_transaction_control("CREATE TABLE \"a;b\" (id INTEGER); COMMIT;", false),
            Some("COMMIT")
        );
        assert_eq!(
            find_session_pragma("CREATE TABLE \"a;b\" (id INTEGER); PRAGMA foreign_keys = OFF;"),
            Some("foreign_keys")
        );
    }

    #[test]
    fn detects_session_pragma_assignments() {
        for (sql, pragma) in [
            ("PRAGMA foreign_keys = OFF;", "foreign_keys"),
            (
                "pragma ignore_check_constraints=ON;",
                "ignore_check_constraints",
            ),
            ("PRAGMA defer_foreign_keys(ON);", "defer_foreign_keys"),
            ("PRAGMA main.query_only = ON;", "query_only"),
            ("PRAGMA \"writable_schema\" = ON;", "writable_schema"),
            ("PRAGMA [busy_timeout] = 0;", "busy_timeout"),
            ("PRAGMA `synchronous` = OFF;", "synchronous"),
            (
                "CREATE TABLE t (id INTEGER); PRAGMA journal_mode = DELETE;",
                "journal_mode",
            ),
            ("/* /* */ PRAGMA foreign_keys = OFF;", "foreign_keys"),
            // Audit4 medium: the rest of the session-state
            // set — each is reset to its baseline by the
            // runner/pool and may not be set by a migration.
            ("PRAGMA read_uncommitted = ON;", "read_uncommitted"),
            ("PRAGMA secure_delete = FAST;", "secure_delete"),
            ("PRAGMA cache_spill = OFF;", "cache_spill"),
            ("PRAGMA max_page_count = 10;", "max_page_count"),
            ("PRAGMA threads = 4;", "threads"),
            ("PRAGMA soft_heap_limit = 1000000;", "soft_heap_limit"),
            ("PRAGMA legacy_file_format = ON;", "legacy_file_format"),
            // Audit5: `checkpoint_fullfsync` (the old
            // `checkpoint_fullsync` spelling named no real
            // pragma) and the rest of the bundled-list
            // audit.
            ("PRAGMA checkpoint_fullfsync = ON;", "checkpoint_fullfsync"),
            ("PRAGMA fullfsync = ON;", "fullfsync"),
            (
                "PRAGMA empty_result_callbacks = ON;",
                "empty_result_callbacks",
            ),
            ("PRAGMA default_cache_size = 123;", "default_cache_size"),
            ("PRAGMA hard_heap_limit = 1000000;", "hard_heap_limit"),
            ("PRAGMA auto_vacuum = FULL;", "auto_vacuum"),
            ("PRAGMA page_size = 8192;", "page_size"),
            ("PRAGMA encoding = 'UTF-16le';", "encoding"),
            (
                "PRAGMA temp_store_directory = '/tmp';",
                "temp_store_directory",
            ),
            (
                "PRAGMA data_store_directory = '/tmp';",
                "data_store_directory",
            ),
            ("PRAGMA lock_proxy_file = '/tmp/x';", "lock_proxy_file"),
            ("PRAGMA schema_version = 99;", "schema_version"),
        ] {
            assert_eq!(find_session_pragma(sql), Some(pragma), "{sql}");
        }
        // Reads and persistent header pragmas are allowed;
        // literals/comments never match.
        for sql in [
            "PRAGMA foreign_keys;",
            "PRAGMA main.foreign_keys;",
            "PRAGMA user_version = 3;",
            "PRAGMA application_id = 42;",
            "PRAGMA foreign_key_check;",
            // Audit5 audit: read-only reports and one-shot
            // actions carry no session state. `page_count`'s
            // setter form is ignored by SQLite.
            "PRAGMA page_count = 10;",
            "PRAGMA optimize(0x10002);",
            "PRAGMA wal_checkpoint(TRUNCATE);",
            "PRAGMA incremental_vacuum(10);",
            "PRAGMA shrink_memory;",
            "PRAGMA integrity_check;",
            "INSERT INTO t VALUES ('PRAGMA foreign_keys = OFF');",
            "-- PRAGMA foreign_keys = OFF\nCREATE TABLE t (id INTEGER);",
            "CREATE TABLE pragma (foreign_keys INTEGER);",
        ] {
            assert_eq!(find_session_pragma(sql), None, "{sql}");
        }
    }

    /// Audit6 M1: `EXPLAIN [QUERY PLAN]` and BOM forms of
    /// a session-pragma assignment are detected; reads and
    /// persistent header pragmas in those forms stay
    /// allowed.
    #[test]
    fn detects_session_pragma_explain_and_bom() {
        for (sql, pragma) in [
            // Audit6 M1: EXPLAIN [QUERY PLAN] does not make
            // a pragma assignment inert — SQLite applies it
            // while preparing — and a BOM before the
            // statement does not hide it. `hard_heap_limit`
            // is the critical case: process-global and only
            // lowerable, so no reset can undo a bypass.
            ("EXPLAIN PRAGMA foreign_keys = OFF;", "foreign_keys"),
            (
                "explain query plan pragma main.query_only = ON;",
                "query_only",
            ),
            (
                "EXPLAIN QUERY PLAN PRAGMA \"writable_schema\"(ON);",
                "writable_schema",
            ),
            ("EXPLAIN /* c */ PRAGMA busy_timeout = 0;", "busy_timeout"),
            (
                "CREATE TABLE t (id INTEGER); EXPLAIN PRAGMA hard_heap_limit = 1000000;",
                "hard_heap_limit",
            ),
            (
                "EXPLAIN QUERY PLAN PRAGMA hard_heap_limit = 1000000;",
                "hard_heap_limit",
            ),
            ("\u{feff}PRAGMA foreign_keys = OFF;", "foreign_keys"),
            (
                "CREATE TABLE t (id INTEGER); \u{feff}PRAGMA ignore_check_constraints = ON;",
                "ignore_check_constraints",
            ),
            (
                "\u{feff}EXPLAIN QUERY PLAN PRAGMA hard_heap_limit = 1000000;",
                "hard_heap_limit",
            ),
            (
                "EXPLAIN \u{feff}PRAGMA hard_heap_limit = 1000000;",
                "hard_heap_limit",
            ),
            (
                "EXPLAIN QUERY PLAN \u{feff} PRAGMA activate_extensions = ON;",
                "activate_extensions",
            ),
            (
                "\u{feff} \u{feff}PRAGMA [synchronous] = OFF;",
                "synchronous",
            ),
        ] {
            assert_eq!(find_session_pragma(sql), Some(pragma), "{sql}");
        }
        for sql in [
            // Audit6: EXPLAIN/BOM forms of reads and of
            // persistent header pragmas stay allowed, as
            // does EXPLAIN of an ordinary statement.
            "EXPLAIN PRAGMA foreign_keys;",
            "EXPLAIN QUERY PLAN PRAGMA user_version = 3;",
            "EXPLAIN SELECT 1;",
            "EXPLAIN QUERY PLAN SELECT * FROM t;",
            "\u{feff}PRAGMA foreign_keys;",
            "\u{feff}CREATE TABLE t (id INTEGER);",
        ] {
            assert_eq!(find_session_pragma(sql), None, "{sql}");
        }
    }

    /// Audit7 M1: SQLite accepts a single-quoted literal
    /// as the pragma name/schema, so those spellings are
    /// detected (including under `EXPLAIN`); single-quoted
    /// reads, `user_version`, and ordinary literals stay
    /// allowed.
    #[test]
    fn detects_session_pragma_single_quoted_name() {
        for (sql, pragma) in [
            ("PRAGMA 'foreign_keys' = OFF;", "foreign_keys"),
            ("PRAGMA 'FOREIGN_KEYS'(OFF);", "foreign_keys"),
            ("PRAGMA main . 'foreign_keys' (OFF);", "foreign_keys"),
            ("PRAGMA 'main' . 'foreign_keys' = OFF;", "foreign_keys"),
            (
                "pragma 'ignore_check_constraints'=ON;",
                "ignore_check_constraints",
            ),
            ("PRAGMA'foreign_keys'=OFF;", "foreign_keys"),
            ("PRAGMA main.'query_only' = ON;", "query_only"),
            ("PRAGMA 'main'.busy_timeout = 0;", "busy_timeout"),
            ("PRAGMA 'main'.'writable_schema'(ON);", "writable_schema"),
            ("PRAGMA \"main\".'synchronous' = OFF;", "synchronous"),
            ("PRAGMA [main].'synchronous' = OFF;", "synchronous"),
            ("PRAGMA `main`.'synchronous' = OFF;", "synchronous"),
            ("PRAGMA 'temp'.'foreign_keys' = OFF;", "foreign_keys"),
            // A quoted schema spanning several blanked
            // words still qualifies the name after the dot.
            ("PRAGMA 'my schema'.'foreign_keys' = OFF;", "foreign_keys"),
            ("PRAGMA \"my schema\".'foreign_keys' = OFF;", "foreign_keys"),
            ("PRAGMA 'ma.in'.'foreign_keys' = OFF;", "foreign_keys"),
            (
                "PRAGMA /* c */ 'foreign_keys' /* c */ = OFF;",
                "foreign_keys",
            ),
            (
                "PRAGMA main /* c */ . /* c */ 'foreign_keys' = OFF;",
                "foreign_keys",
            ),
            ("PRAGMA 'foreign_keys' = 'OFF';", "foreign_keys"),
            ("PRAGMA 'encoding' = 'UTF-16le';", "encoding"),
            (
                "CREATE TABLE t (id INTEGER); PRAGMA 'hard_heap_limit' = 1000000;",
                "hard_heap_limit",
            ),
            // Audit7 M1 under EXPLAIN [QUERY PLAN] (audit6):
            // the assignment still applies while preparing.
            ("EXPLAIN PRAGMA 'foreign_keys' = OFF;", "foreign_keys"),
            (
                "explain query plan pragma main.'hard_heap_limit' = 1000000;",
                "hard_heap_limit",
            ),
            (
                "EXPLAIN PRAGMA 'main'.'activate_extensions' = ON;",
                "activate_extensions",
            ),
            ("\u{feff}PRAGMA 'foreign_keys' = OFF;", "foreign_keys"),
        ] {
            assert_eq!(find_session_pragma(sql), Some(pragma), "{sql}");
        }
        for sql in [
            // Reads and persistent header pragmas in
            // single-quoted form stay allowed.
            "PRAGMA 'foreign_keys';",
            "PRAGMA main.'foreign_keys';",
            "PRAGMA 'main'.foreign_keys;",
            "PRAGMA 'user_version' = 3;",
            "PRAGMA main.'user_version' = 3;",
            "PRAGMA 'main'.'application_id' = 42;",
            "EXPLAIN PRAGMA 'foreign_keys';",
            "EXPLAIN QUERY PLAN PRAGMA 'user_version' = 3;",
            // Ordinary literals are data, never a pragma
            // assignment — including one holding a `;`.
            "VALUES ('PRAGMA foreign_keys = OFF');",
            "INSERT INTO t VALUES ('PRAGMA foreign_keys = OFF');",
            "INSERT INTO t VALUES ('x; PRAGMA foreign_keys = OFF; COMMIT');",
            "SELECT 'PRAGMA foreign_keys = OFF';",
            "EXPLAIN SELECT 'PRAGMA foreign_keys = OFF';",
            "CREATE TABLE t (x TEXT DEFAULT 'PRAGMA foreign_keys = OFF');",
            // Names SQLite does not recognise are no-ops:
            // the doubled quote does not reassemble, and
            // `=` inside the quoted name is not an assignment.
            "PRAGMA 'foreign''keys' = OFF;",
            "PRAGMA 'foreign_keys=OFF';",
        ] {
            assert_eq!(find_session_pragma(sql), None, "{sql}");
            assert_eq!(find_transaction_control(sql, false), None, "{sql}");
        }
    }

    /// Audit6: the marker/executable scanners treat a BOM
    /// as whitespace, like SQLite does before a statement —
    /// a BOM-saved file's markers are recognised and
    /// BOM-only SQL is not executable.
    #[test]
    fn bom_marker_and_executable_scanners() {
        assert_eq!(
            parse_irreversible_marker("\u{feff}-- relora:irreversible drops data\n").unwrap(),
            Some("drops data".to_owned())
        );
        assert!(has_no_transaction_marker(
            "\u{feff}-- relora:no-transaction\nVACUUM;"
        ));
        assert!(!has_executable_sql("\u{feff}"));
        assert!(!has_executable_sql("\u{feff}-- just a comment\n"));
        assert!(!has_executable_sql("\u{feff}; -- c\n;"));
        assert!(has_executable_sql("\u{feff}SELECT 1;"));
        assert!(has_executable_sql("\u{feff}-- c\nSELECT 1;"));
    }
}

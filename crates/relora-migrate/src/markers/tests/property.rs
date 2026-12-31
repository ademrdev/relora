//! Property-based tests for migration markers and SQL scanners
//! (spec 0001 PR 7).
//!
//! Invariants: every scanner entry point
//! (`parse_irreversible_marker`, `has_no_transaction_marker`,
//! `has_executable_sql`, `find_transaction_control`,
//! `find_session_pragma`) is total on arbitrary SQL text — no
//! panics, and outputs stay within their documented codomains;
//! valid markers round-trip (construct -> parse -> same
//! classification) under whitespace/BOM/comment variation;
//! near-miss markers are rejected, never silently treated as
//! comments; transaction control and session-pragma assignments
//! are detected in every spelling SQLite accepts and ignored
//! inside literals and comments.

use proptest::prelude::*;

use super::{
    find_session_pragma, find_transaction_control, has_executable_sql, has_no_transaction_marker,
    irreversible_reason, parse_irreversible_marker,
};
use crate::error::Error;

const TRANSACTION_KEYWORDS: &[&str] = &[
    "BEGIN",
    "COMMIT",
    "END",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE",
    "VACUUM",
    "ATTACH",
    "DETACH",
];

const SESSION_PRAGMAS: &[&str] = &[
    "foreign_keys",
    "busy_timeout",
    "query_only",
    "hard_heap_limit",
    "synchronous",
    "journal_mode",
    "ignore_check_constraints",
    "writable_schema",
];

/// SQL-flavoured token soup: markers, comment/literal delimiters,
/// keywords and pragma fragments in arbitrary order, so the
/// lexer's state machine is exercised far harder than by uniform
/// random text.
fn sql_soup() -> impl Strategy<Value = String> {
    let token = proptest::sample::select(vec![
        "-- relora:irreversible",
        "-- relora:no-transaction",
        "--",
        "/*",
        "*/",
        "'",
        "\"",
        "`",
        "[",
        "]",
        ";",
        "COMMIT",
        "BEGIN",
        "ROLLBACK",
        "END",
        "PRAGMA",
        "foreign_keys",
        "user_version",
        "=",
        "OFF",
        "(",
        ")",
        "CREATE TRIGGER trg AFTER INSERT ON t BEGIN",
        "SELECT 1",
        "EXPLAIN",
        "QUERY PLAN",
        "main",
        ".",
        "VACUUM",
        "\u{feff}",
        "\n",
        " ",
        "x",
        "'foreign_keys'",
        "-- comment\n",
        "/* comment */",
        "VALUES ('COMMIT')",
        "relora:irreversible",
        "3",
    ]);
    proptest::collection::vec(token, 0..40).prop_map(|tokens| tokens.concat())
}

fn whitespace() -> impl Strategy<Value = &'static str> {
    proptest::sample::select(vec!["", " ", "  ", "\t", "\u{feff}", " \u{feff} "])
}

fn comment_lines() -> impl Strategy<Value = Vec<&'static str>> {
    proptest::collection::vec(
        proptest::sample::select(vec!["", "  ", "-- a comment", "/* block */", "\u{feff}"]),
        0..3,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_marker_scanners_never_panic_on_arbitrary_sql(
        sql in prop_oneof![
            sql_soup(),
            proptest::collection::vec(any::<char>(), 0..200)
                .prop_map(|chars| chars.into_iter().collect::<String>()),
        ],
    ) {
        // Irreversible marker: typed error or a non-empty reason
        // on a file with no executable SQL.
        let parsed = parse_irreversible_marker(&sql);
        match &parsed {
            Ok(Some(reason)) => {
                prop_assert!(!reason.is_empty());
                prop_assert!(!has_executable_sql(&sql));
            }
            Ok(None) => {}
            Err(error) => {
                prop_assert!(
                    matches!(error, Error::InvalidIrreversibleMarker { .. }),
                    "{error:?}"
                );
            }
        }
        prop_assert_eq!(irreversible_reason(&sql), parsed.ok().flatten());

        // No-transaction marker is exactly a trimmed marker line.
        let expected_no_transaction = sql.lines().any(|line| {
            line.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
                == "-- relora:no-transaction"
        });
        prop_assert_eq!(has_no_transaction_marker(&sql), expected_no_transaction);

        // Transaction control: only documented keywords, and
        // allowing outside-transaction statements can only
        // remove VACUUM/ATTACH/DETACH findings, never invent one.
        if let Some(keyword) = find_transaction_control(&sql, false) {
            prop_assert!(TRANSACTION_KEYWORDS.contains(&keyword), "{keyword}");
        }
        if let Some(keyword) = find_transaction_control(&sql, true) {
            prop_assert!(
                ["BEGIN", "COMMIT", "END", "ROLLBACK", "SAVEPOINT", "RELEASE"]
                    .contains(&keyword),
                "{keyword}"
            );
        }

        // Session pragma: a canonical (lowercase) pragma name.
        if let Some(pragma) = find_session_pragma(&sql) {
            prop_assert!(!pragma.is_empty());
            prop_assert!(
                pragma
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '_'),
                "{pragma}"
            );
        }
    }

    #[test]
    fn prop_irreversible_marker_round_trip(
        words in proptest::collection::vec(
            proptest::sample::select(vec!["drops", "data", "no", "way", "back", "v2"]),
            0..5,
        ),
        before in comment_lines(),
        after in comment_lines(),
        leading in whitespace(),
        trailing in whitespace(),
    ) {
        let reason = words.join(" ");
        let separator = if reason.is_empty() { "" } else { " " };
        let mut lines: Vec<String> = before.into_iter().map(str::to_owned).collect();
        lines.push(format!(
            "{leading}-- relora:irreversible{separator}{reason}{trailing}"
        ));
        lines.extend(after.into_iter().map(str::to_owned));
        let sql = lines.join("\n");
        let expected = if reason.is_empty() {
            "no reason given".to_owned()
        } else {
            reason
        };
        prop_assert_eq!(parse_irreversible_marker(&sql).unwrap(), Some(expected));
    }

    #[test]
    fn prop_irreversible_near_miss_markers_are_rejected(
        form in 0_usize..6,
        reason in proptest::sample::select(vec!["drops data", "gone", "x"]),
    ) {
        let sql = match form {
            0 => format!("--relora:irreversible {reason}\n"),
            1 => format!("--- relora:irreversible {reason}\n"),
            2 => format!("--\trelora:irreversible {reason}\n"),
            3 => "-- relora:irreversiblefoo\n".to_owned(),
            // A second marker line is malformed, not last-wins.
            4 => format!(
                "-- relora:irreversible {reason}\n-- relora:irreversible {reason}\n"
            ),
            // A marker mixed with executable SQL must not
            // silently never revert.
            _ => format!("-- relora:irreversible {reason}\nSELECT 1;\n"),
        };
        let error = parse_irreversible_marker(&sql).unwrap_err();
        prop_assert!(
            matches!(error, Error::InvalidIrreversibleMarker { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn prop_no_transaction_marker_round_trip(
        leading in whitespace(),
        trailing in whitespace(),
        suffix in proptest::sample::select(vec!["x", " extra", "-x", ":now"]),
    ) {
        let valid = format!("CREATE TABLE t (id INTEGER);\n{leading}-- relora:no-transaction{trailing}\nVACUUM;");
        prop_assert!(has_no_transaction_marker(&valid));
        // The marker line must be exact: a suffixed line is an
        // ordinary comment, not the marker.
        let suffixed = format!("-- relora:no-transaction{suffix}\nVACUUM;");
        prop_assert!(!has_no_transaction_marker(&suffixed));
    }

    #[test]
    fn prop_executable_sql_classification(
        comments in comment_lines(),
        statement in proptest::sample::select(vec![
            "SELECT 1;",
            "CREATE TABLE t (id INTEGER);",
            "INSERT INTO t VALUES (1);",
        ]),
        semicolons in proptest::collection::vec(Just(";"), 0..4),
    ) {
        let mut lines: Vec<String> = comments.into_iter().map(str::to_owned).collect();
        lines.push(semicolons.concat());
        let comment_only = lines.join("\n");
        prop_assert!(!has_executable_sql(&comment_only), "{comment_only:?}");
        let with_statement = format!("{comment_only}\n{statement}");
        prop_assert!(has_executable_sql(&with_statement), "{with_statement:?}");
    }

    #[test]
    fn prop_transaction_control_detected_after_benign_prefix(
        case in proptest::sample::select(vec![
            ("BEGIN;", "BEGIN", true),
            ("COMMIT;", "COMMIT", true),
            ("END;", "END", true),
            ("ROLLBACK;", "ROLLBACK", true),
            ("SAVEPOINT x;", "SAVEPOINT", true),
            ("RELEASE x;", "RELEASE", true),
            ("VACUUM;", "VACUUM", false),
            ("ATTACH DATABASE 'x.db' AS x;", "ATTACH", false),
            ("DETACH x;", "DETACH", false),
        ]),
        prefix in proptest::sample::select(vec![
            "",
            "CREATE TABLE t (id INTEGER); ",
            "-- COMMIT\n",
            "INSERT INTO t VALUES ('COMMIT; BEGIN'); ",
            "/* ROLLBACK; */ ",
            "\u{feff}",
        ]),
        lowercase in any::<bool>(),
    ) {
        let (statement, keyword, always_rejected) = case;
        let statement = if lowercase {
            statement.to_ascii_lowercase()
        } else {
            statement.to_owned()
        };
        let sql = format!("{prefix}{statement}");
        prop_assert_eq!(find_transaction_control(&sql, false), Some(keyword), "{}", sql);
        // A no-transaction migration may VACUUM/ATTACH/DETACH but
        // still may not drive transactions itself.
        prop_assert_eq!(
            find_transaction_control(&sql, true),
            always_rejected.then_some(keyword),
            "{}", sql
        );
    }

    #[test]
    fn prop_scanners_ignore_literals_and_comments(
        keyword in proptest::sample::select(vec!["BEGIN", "COMMIT", "ROLLBACK", "VACUUM"]),
        pragma in proptest::sample::select(SESSION_PRAGMAS.to_vec()),
        form in 0_usize..4,
    ) {
        let sql = match form {
            0 => format!("INSERT INTO t VALUES ('{keyword}; PRAGMA {pragma} = OFF');"),
            1 => format!("-- {keyword}; PRAGMA {pragma} = OFF\nSELECT 1;"),
            2 => format!("/* {keyword}; PRAGMA {pragma} = OFF */ SELECT 1;"),
            _ => format!("CREATE TABLE \"{keyword}\" ({pragma} INTEGER);"),
        };
        prop_assert_eq!(find_transaction_control(&sql, false), None, "{}", sql);
        prop_assert_eq!(find_session_pragma(&sql), None, "{}", sql);
    }

    #[test]
    fn prop_session_pragma_assignment_detected_in_all_spellings(
        pragma in proptest::sample::select(SESSION_PRAGMAS.to_vec()),
        spelling in 0_usize..9,
        explain in proptest::sample::select(vec![
            "",
            "EXPLAIN ",
            "EXPLAIN QUERY PLAN ",
            "explain query plan ",
        ]),
        uppercase in any::<bool>(),
    ) {
        let name = if uppercase {
            pragma.to_ascii_uppercase()
        } else {
            pragma.to_owned()
        };
        let statement = match spelling {
            0 => format!("PRAGMA {name} = OFF;"),
            1 => format!("PRAGMA {name}(OFF);"),
            2 => format!("PRAGMA main.{name} = OFF;"),
            3 => format!("PRAGMA \"{name}\" = OFF;"),
            4 => format!("PRAGMA [{name}] = OFF;"),
            5 => format!("PRAGMA `{name}` = OFF;"),
            6 => format!("PRAGMA '{name}' = OFF;"),
            7 => format!("PRAGMA main.'{name}' = OFF;"),
            _ => format!("PRAGMA 'main'.{name} = OFF;"),
        };
        let sql = format!("{explain}{statement}");
        prop_assert_eq!(find_session_pragma(&sql), Some(pragma), "{}", sql);
    }

    #[test]
    fn prop_session_pragma_reads_and_header_pragmas_allowed(
        pragma in proptest::sample::select(SESSION_PRAGMAS.to_vec()),
        form in 0_usize..5,
    ) {
        let sql = match form {
            0 => format!("PRAGMA {pragma};"),
            1 => format!("PRAGMA main.{pragma};"),
            2 => format!("EXPLAIN PRAGMA {pragma};"),
            // Persistent header pragmas are not session state.
            3 => "PRAGMA user_version = 3;".to_owned(),
            _ => "PRAGMA application_id = 42;".to_owned(),
        };
        prop_assert_eq!(find_session_pragma(&sql), None, "{}", sql);
    }
}

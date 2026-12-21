//! Migration file markers and SQL text lexing: irreversible and
//! no-transaction markers, executable-SQL detection.
//!
//! Split from `migration` for the file-size standard (audit A3-M1);
//! public items are re-exported from `migration` unchanged.

use crate::error::{Error, Result};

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

/// Returns the irreversible reason if the down SQL carries the marker.
///
/// The marker is a line of the form `-- relora:irreversible <reason>`.
/// A marker without a reason yields `"no reason given"`.
#[must_use]
pub fn irreversible_reason(down_sql: &str) -> Option<String> {
    parse_irreversible_marker(down_sql).ok().flatten()
}

/// Parses the irreversible marker strictly.
///
/// The marker line must be exactly `-- relora:irreversible` optionally
/// followed by whitespace and a reason (so `-- relora:irreversiblefoo`
/// does not match), and every other line must be blank or a comment:
/// a marker mixed with executable SQL is an error, not a migration
/// that silently never reverts.
///
/// # Errors
///
/// Returns [`Error::InvalidIrreversibleMarker`] when a marker-like line
/// is malformed or combined with executable SQL. Version/name in the
/// error are filled by the caller via [`crate::Migration::validate`]; here
/// they are zero/empty placeholders replaced before surfacing.
pub fn parse_irreversible_marker(down_sql: &str) -> Result<Option<String>> {
    let mut reason: Option<String> = None;
    for line in down_sql.lines() {
        let trimmed = trim_sql(line);
        if trimmed.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("-- relora:irreversible") {
            if (!rest.is_empty() && !rest.starts_with(char::is_whitespace)) || reason.is_some() {
                return Err(marker_error());
            }
            let text = rest.trim();
            reason = Some(if text.is_empty() {
                "no reason given".to_owned()
            } else {
                text.to_owned()
            });
        } else if is_near_miss_marker(trimmed) {
            // e.g. `--relora:irreversible` or `--\trelora:irreversible`:
            // clearly meant as the marker, but not the exact form.
            // Reject loudly instead of treating it as a plain comment
            // (audit A2-H2).
            return Err(marker_error());
        }
    }
    if has_executable_sql(down_sql) && reason.is_some() {
        return Err(marker_error());
    }
    Ok(reason)
}

/// Whether a comment line looks like a malformed irreversible marker:
/// dashes, optional whitespace, then `relora:irreversible`, without
/// being the exact `-- relora:irreversible` form.
fn is_near_miss_marker(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix("--") else {
        return false;
    };
    rest.trim_start_matches('-')
        .trim_start()
        .starts_with("relora:irreversible")
        && !trimmed.starts_with("-- relora:irreversible")
}

/// Whether SQL text contains anything executable: non-whitespace,
/// non-semicolon content outside line (`--`) and block (`/* */`)
/// comments. Block comments do **not** nest — SQLite ends one
/// at the first `*/`, and this matches the transaction-control
/// scanner's blanking (audit3 low): `/* /* */ SELECT 1;` has
/// executable SQL. (Postgres nests block comments, so a
/// Postgres file relying on nesting to comment out text after
/// the first `*/` is treated as executable here — validation
/// stays on the strict side for that exotic form.) Bare
/// semicolons are empty statements, so `;`-only SQL is not
/// executable (audit A3 low). A UTF-8 BOM counts as
/// whitespace (SQLite skips it before a statement), so
/// BOM-only or BOM-plus-comments SQL is not executable
/// either (audit6).
///
/// This is a lexical approximation: comment markers inside string
/// literals or dollar-quoted bodies can confuse it, which can only
/// make validation stricter or looser for exotic down files, never
/// execute anything.
#[must_use]
pub fn has_executable_sql(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut in_block_comment = false;
    while i < bytes.len() {
        if in_block_comment {
            // Non-nesting: the first `*/` ends the comment,
            // however many `/*` appeared inside it.
            if bytes[i..].starts_with(b"*/") {
                in_block_comment = false;
                i += 2;
            } else {
                i += 1;
            }
        } else if bytes[i..].starts_with(b"--") {
            // Line comment: skip to end of line.
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i..].starts_with(b"/*") {
            in_block_comment = true;
            i += 2;
        } else if bytes[i..].starts_with("\u{feff}".as_bytes()) {
            i += "\u{feff}".len();
        } else if bytes[i].is_ascii_whitespace() || bytes[i] == b';' {
            i += 1;
        } else {
            return true;
        }
    }
    false
}

pub(crate) fn marker_error() -> Error {
    Error::InvalidIrreversibleMarker {
        version: 0,
        name: String::new(),
    }
}

/// Whether the SQL carries the `-- relora:no-transaction` marker.
#[must_use]
pub fn has_no_transaction_marker(sql: &str) -> bool {
    // `trim_sql`, not `trim`: a BOM before the marker (a
    // file saved with one) must not hide it (audit6).
    sql.lines()
        .any(|line| trim_sql(line) == "-- relora:no-transaction")
}

/// Finds transaction-control SQL the SQLite runner must
/// reject before executing a migration: `BEGIN`, `COMMIT`,
/// `END`, `ROLLBACK`, `SAVEPOINT`, `RELEASE` in any
/// migration (the runner owns the transaction and its
/// tracking bookkeeping; a stray `COMMIT` would commit the
/// tracking state early and make the runner's own commit
/// fail after the migration actually applied), plus —
/// unless `allow_outside_transaction` (a `no-transaction`
/// migration) — `VACUUM`, `ATTACH`, and `DETACH`, which
/// cannot run inside a transaction at all.
///
/// Lexical scan only: comments and string literals are
/// blanked first, so `'COMMIT'` in a string never matches.
/// A BOM before a keyword is already handled here:
/// [`statement_words`] splits on it like any other
/// non-identifier character, so `\u{feff}COMMIT;` is
/// caught (audit6 verified; the session-pragma scan,
/// which anchors at the statement start, needed an
/// explicit strip). `EXPLAIN COMMIT` and friends are
/// deliberately not flagged: unlike a `PRAGMA`
/// assignment, transaction control under `EXPLAIN` is
/// only listed as bytecode, never executed.
/// and `CREATE TRIGGER ... BEGIN ... END` bodies are not
/// mistaken for transaction control. Returns the offending
/// keyword.
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(crate) fn find_transaction_control(
    sql: &str,
    allow_outside_transaction: bool,
) -> Option<&'static str> {
    for statement in top_level_statements(sql) {
        let Some(first) = statement_words(&statement).next() else {
            continue;
        };
        match first.to_ascii_uppercase().as_str() {
            "BEGIN" => return Some("BEGIN"),
            "COMMIT" => return Some("COMMIT"),
            "END" => return Some("END"),
            "ROLLBACK" => return Some("ROLLBACK"),
            "SAVEPOINT" => return Some("SAVEPOINT"),
            "RELEASE" => return Some("RELEASE"),
            "VACUUM" if !allow_outside_transaction => return Some("VACUUM"),
            "ATTACH" if !allow_outside_transaction => return Some("ATTACH"),
            "DETACH" if !allow_outside_transaction => return Some("DETACH"),
            _ => {}
        }
    }
    None
}

/// Session-state pragmas a SQLite migration may not set.
/// The runner owns the connection for the whole run, so a
/// migration setting one of these would poison every later
/// migration (and the tracking bookkeeping) in the run —
/// `foreign_keys = OFF` in a `no-transaction` file,
/// `ignore_check_constraints = ON`, a changed
/// `busy_timeout`, and so on. Read-only pragma queries
/// (`PRAGMA foreign_keys;`) and persistent header pragmas
/// (`user_version`, `application_id`) are not session state
/// and stay allowed. The runner also resets these to its
/// baseline after every migration, so a form this lexical
/// scan cannot see still cannot leak into the next one —
/// except the process-global/per-file directory pragmas
/// (`temp_store_directory`, `data_store_directory`,
/// `lock_proxy_file`), which clear only outside a
/// transaction (audit8 M1: clearing inside the run's
/// transaction can fail when a second connection set
/// the global value mid-run), so a mid-run set is
/// deferred to the next outside-transaction reset.
///
/// Audit5: the list was re-audited against the full
/// `PRAGMA pragma_list` of the bundled SQLite (3.54.1 via
/// libsqlite3-sys 0.40). `checkpoint_fullsync` was a
/// misspelling of `checkpoint_fullfsync` — an unknown
/// pragma SQLite silently ignores, so neither the scan nor
/// the resets ever did anything for it. Also added:
/// `fullfsync`, `empty_result_callbacks`,
/// `default_cache_size` (persistent header cookie plus the
/// session `cache_size`; the resets clear the cookie),
/// `hard_heap_limit` (process-global, and the pragma can
/// only lower it, never raise or deactivate it — a reset
/// cannot undo it, so rejecting it here is the only
/// defense), `auto_vacuum` / `page_size` / `encoding`
/// (session "next" values a later `VACUUM` or database
/// creation would silently apply), `temp_store_directory`
/// / `data_store_directory` / `lock_proxy_file`
/// (process-global or per-file state), and `schema_version`
/// (persistent, but subverting the schema cookie is
/// dangerous and no reset can know the original value).
/// `activate_extensions`, `parser_trace`, `sql_trace`, and
/// the `vdbe_*` traces exist only in CEROD/debug builds,
/// not the bundled release build; they are rejected anyway
/// so a foreign SQLite cannot smuggle session state past
/// the scan, and both reset batches (pool and migrator)
/// set them `OFF` for the same reason (audit6 L1:
/// `activate_extensions` was missing from the batches). `legacy_file_format` likewise no longer
/// exists in the bundled build and is kept for older
/// SQLite versions.
///
/// Everything else in the bundled list is deliberately
/// allowed: read-only reports (`collation_list`,
/// `compile_options`, `data_version`, `database_list`,
/// `foreign_key_check`, `foreign_key_list`,
/// `freelist_count`, `function_list`, `index_info`,
/// `index_list`, `index_xinfo`, `integrity_check`,
/// `module_list`, `page_count` — its setter form is
/// ignored by SQLite — `pragma_list`, `quick_check`,
/// `table_info`, `table_list`, `table_xinfo`), one-shot
/// actions with no session state (`incremental_vacuum`,
/// `optimize`, `shrink_memory`, `wal_checkpoint`), and the
/// persistent header values above.
const SESSION_PRAGMAS: &[&str] = &[
    "activate_extensions",
    "analysis_limit",
    "auto_vacuum",
    "automatic_index",
    "busy_timeout",
    "cache_size",
    "cache_spill",
    "case_sensitive_like",
    "cell_size_check",
    "checkpoint_fullfsync",
    "count_changes",
    "data_store_directory",
    "default_cache_size",
    "defer_foreign_keys",
    "empty_result_callbacks",
    "encoding",
    "foreign_keys",
    "full_column_names",
    "fullfsync",
    "hard_heap_limit",
    "ignore_check_constraints",
    "journal_mode",
    "journal_size_limit",
    "legacy_alter_table",
    "legacy_file_format",
    "lock_proxy_file",
    "locking_mode",
    "max_page_count",
    "mmap_size",
    "page_size",
    "parser_trace",
    "query_only",
    "read_uncommitted",
    "recursive_triggers",
    "reverse_unordered_selects",
    "schema_version",
    "secure_delete",
    "short_column_names",
    "soft_heap_limit",
    "sql_trace",
    "synchronous",
    "temp_store",
    "temp_store_directory",
    "threads",
    "trusted_schema",
    "vdbe_addoptrace",
    "vdbe_debug",
    "vdbe_eqp",
    "vdbe_listing",
    "vdbe_trace",
    "wal_autocheckpoint",
    "writable_schema",
];

/// Finds a session-state `PRAGMA` assignment (see
/// [`SESSION_PRAGMAS`]) in SQLite migration SQL, in any of
/// its spellings: `PRAGMA name = value`, `PRAGMA name(value)`,
/// schema-qualified (`PRAGMA main.name = value`), and with a
/// quoted name (`PRAGMA "foreign_keys" = OFF`). Returns the
/// canonical pragma name.
///
/// Audit7 M1: SQLite also accepts a single-quoted string
/// literal where the pragma name (or schema) belongs —
/// `PRAGMA 'foreign_keys' = OFF`, `PRAGMA main.'foreign_keys'
/// = OFF`, `PRAGMA 'main'.foreign_keys = OFF` all execute —
/// so [`blank_comments_and_literals`] keeps a single-quoted
/// token in that position visible instead of blanking it
/// like an ordinary literal.
///
/// Audit6 M1: an `EXPLAIN` / `EXPLAIN QUERY PLAN` prefix
/// does not make a pragma assignment inert — SQLite
/// applies the assignment while preparing the statement,
/// so `EXPLAIN PRAGMA foreign_keys = OFF` really turns
/// foreign keys off (and `EXPLAIN QUERY PLAN PRAGMA
/// hard_heap_limit = ...` would lower the process-global
/// limit no reset can undo). The prefix is stripped
/// before scanning. A UTF-8 BOM is likewise stripped
/// wherever whitespace may appear ([`trim_sql_start`]):
/// SQLite skips it before a statement, so
/// `\u{feff}PRAGMA ...` executes too.
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(crate) fn find_session_pragma(sql: &str) -> Option<&'static str> {
    for statement in top_level_statements(sql) {
        let mut rest = trim_sql_start(&statement);
        // Optional EXPLAIN [QUERY PLAN] prefix (see above).
        // The grammar is exact: `EXPLAIN QUERY PRAGMA ...`
        // without PLAN is a SQLite syntax error that never
        // executes, so it needs no rejection.
        if let Some(after_explain) = strip_word(rest, "EXPLAIN") {
            rest = trim_sql_start(after_explain);
            if let Some(after_query) = strip_word(rest, "QUERY") {
                let after_query = trim_sql_start(after_query);
                if let Some(after_plan) = strip_word(after_query, "PLAN") {
                    rest = trim_sql_start(after_plan);
                }
            }
        }
        let Some(after_pragma) = strip_word(rest, "PRAGMA") else {
            continue;
        };
        rest = trim_sql_start(after_pragma);
        let Some((first, after_first)) = take_word(rest) else {
            continue;
        };
        // An assignment (`=` or a parenthesized value) sets
        // session state; a bare name only reads it.
        let name = if trim_sql_start(after_first).starts_with(['=', '(']) {
            first
        } else {
            // Schema-qualified: `main.foreign_keys = OFF`.
            // The schema may itself be a quoted name whose
            // blanked text spans several words (`'my
            // schema'.'foreign_keys'`, `'ma.in'.…` with the
            // inner dot blanked), so the pragma name is the
            // word after the last `.` before the assignment,
            // and it must immediately precede that assignment
            // (a bare qualified name is only a read). Any
            // `=`/`(` inside a quoted schema/name was blanked
            // with the quoting, so the first one here is the
            // real assignment.
            let Some(assign) = rest.find(['=', '(']) else {
                continue;
            };
            let Some(dot) = rest[..assign].rfind('.') else {
                continue;
            };
            let Some((name, after_name)) = take_word(trim_sql_start(&rest[dot + 1..assign])) else {
                continue;
            };
            if !trim_sql(after_name).is_empty() {
                continue;
            }
            name
        };
        if let Some(canonical) = SESSION_PRAGMAS
            .iter()
            .find(|pragma| pragma.eq_ignore_ascii_case(name))
        {
            return Some(canonical);
        }
    }
    None
}

/// Splits SQL into top-level statements for keyword
/// scanning: comments and string literals blanked (quoted
/// identifiers kept, so a quoted pragma name stays
/// visible), split on `;`, with `CREATE TRIGGER` bodies
/// removed — their `BEGIN`/`END` and inner statements are
/// not top-level transaction control.
fn top_level_statements(sql: &str) -> Vec<String> {
    let cleaned = blank_comments_and_literals(sql);
    let mut statements = Vec::new();
    let mut in_trigger = false;
    for statement in cleaned.split(';') {
        let words: Vec<String> = statement_words(statement)
            .map(str::to_ascii_uppercase)
            .collect();
        let Some(first) = words.first().map(String::as_str) else {
            continue;
        };
        if in_trigger {
            // Trigger body fragments (split on the body's own
            // semicolons) run until the closing END.
            if first == "END" {
                in_trigger = false;
            }
            continue;
        }
        if first == "CREATE" {
            // CREATE [TEMP|TEMPORARY] TRIGGER
            // [IF NOT EXISTS] opens a body whose BEGIN/END
            // are not transaction control (audit3 low: the
            // IF NOT EXISTS form is a trigger too).
            let trigger = match words.get(1).map(String::as_str) {
                Some("TRIGGER") => true,
                Some("TEMP" | "TEMPORARY") => words.get(2).map(String::as_str) == Some("TRIGGER"),
                _ => false,
            };
            if trigger {
                in_trigger = true;
                continue;
            }
        }
        statements.push(statement.to_owned());
    }
    statements
}

/// Words of one blanked statement (identifier characters).
fn statement_words(statement: &str) -> impl Iterator<Item = &str> {
    statement
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
}

/// Strips a leading keyword (ASCII case-insensitive, whole
/// word) from `text`.
fn strip_word<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let (word, rest) = take_word(text)?;
    word.eq_ignore_ascii_case(keyword).then_some(rest)
}

/// Takes one leading identifier word from `text`.
fn take_word(text: &str) -> Option<(&str, &str)> {
    let end = text
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(text.len());
    (end > 0).then(|| text.split_at(end))
}

/// Whether a single-quoted token starting right after
/// `blanked_prefix` (the already-blanked SQL before it) is
/// in pragma schema/name position: the current statement
/// (text since the last `;`, which only a real separator
/// can produce — separators inside comments, literals, and
/// quoted identifiers are blanked) is `[EXPLAIN [QUERY
/// PLAN]] PRAGMA` followed by nothing (the token is the
/// schema or the name) or by a schema qualifier ending in
/// `.` (the token is the name). The `EXPLAIN` grammar is
/// exact, as in [`find_session_pragma`].
fn in_pragma_name_position(blanked_prefix: &[u8]) -> bool {
    let start = blanked_prefix
        .iter()
        .rposition(|byte| *byte == b';')
        .map_or(0, |separator| separator + 1);
    let Ok(statement) = std::str::from_utf8(&blanked_prefix[start..]) else {
        return false;
    };
    let mut rest = trim_sql_start(statement);
    if let Some(after_explain) = strip_word(rest, "EXPLAIN") {
        rest = trim_sql_start(after_explain);
        if let Some(after_query) = strip_word(rest, "QUERY") {
            let after_query = trim_sql_start(after_query);
            if let Some(after_plan) = strip_word(after_query, "PLAN") {
                rest = trim_sql_start(after_plan);
            }
        }
    }
    let Some(after_pragma) = strip_word(rest, "PRAGMA") else {
        return false;
    };
    let after_pragma = trim_sql(after_pragma);
    after_pragma.is_empty() || after_pragma.ends_with('.')
}

/// Replaces comments and string literals with spaces
/// (preserving byte length and statement separators outside
/// them), so keyword scanning sees only executable
/// structure. Quoted identifiers (`"…"`, `` `…` ``, `[…]`)
/// keep their inner text — a quoted pragma name
/// (`PRAGMA "foreign_keys" = OFF`) must stay visible to the
/// session-pragma scan, and an identifier can never be a
/// statement-leading keyword, so keeping it cannot forge
/// transaction control. Structural punctuation (`;`, `.`,
/// `=`, `(`, `)`) inside a quoted identifier is blanked,
/// though: it is identifier text, not syntax — keeping a
/// `;` would split `CREATE TABLE "a;COMMIT" …` into a
/// forged `COMMIT` fragment (audit4 low), and keeping a
/// `.`/`=`/`(` would let a quoted schema such as
/// `"ma.in"` or `"my=schema"` hide the real qualifier dot
/// or assignment from the pragma scan.
///
/// Audit7 M1: a single-quoted token in pragma schema/name
/// position ([`in_pragma_name_position`]) likewise keeps
/// its inner text, because SQLite executes
/// `PRAGMA 'foreign_keys' = OFF` and
/// `PRAGMA main.'foreign_keys' = OFF`. Every other string
/// literal is still blanked whole, so
/// `VALUES ('PRAGMA foreign_keys = OFF')` stays inert data
/// and never matches.
///
/// Block comments do **not** nest: SQLite ends a block
/// comment at the first `*/` (unlike Postgres), so
/// `/* /* */ COMMIT;` really executes the `COMMIT` and the
/// scan must see it too (audit2 H1).
fn blank_comments_and_literals(sql: &str) -> String {
    // A byte kept from inside a quoted identifier (or a
    // single-quoted pragma name), with structural
    // punctuation blanked (see above).
    fn kept(byte: u8) -> u8 {
        if matches!(byte, b';' | b'.' | b'=' | b'(' | b')') {
            b' '
        } else {
            byte
        }
    }
    let bytes = sql.as_bytes();
    let mut out = vec![b' '; bytes.len()];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"--") {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i..].starts_with(b"/*") {
            i += 2;
            while i < bytes.len() && !bytes[i..].starts_with(b"*/") {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
        } else if bytes[i] == b'\'' {
            // Audit7 M1: keep the inner text only in pragma
            // schema/name position; an ordinary literal
            // (e.g. in `VALUES ('PRAGMA …')`) is blanked.
            let keep = in_pragma_name_position(&out[..i]);
            i += 1;
            while i < bytes.len() {
                if bytes[i] == b'\'' {
                    // Doubled quote is an escaped quote inside
                    // the literal, not the end. It stays
                    // blanked either way, so `'foreign''keys'`
                    // (a name SQLite does not recognise) does
                    // not reassemble into `foreign_keys`.
                    if bytes.get(i + 1) == Some(&b'\'') {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    if keep {
                        out[i] = kept(bytes[i]);
                    }
                    i += 1;
                }
            }
        } else if matches!(bytes[i], b'"' | b'`') {
            let quote = bytes[i];
            i += 1;
            while i < bytes.len() {
                if bytes[i] == quote {
                    if bytes.get(i + 1) == Some(&quote) {
                        i += 2;
                    } else {
                        i += 1;
                        break;
                    }
                } else {
                    out[i] = kept(bytes[i]);
                    i += 1;
                }
            }
        } else if bytes[i] == b'[' {
            i += 1;
            while i < bytes.len() && bytes[i] != b']' {
                out[i] = kept(bytes[i]);
                i += 1;
            }
            i = (i + 1).min(bytes.len());
        } else {
            out[i] = bytes[i];
            i += 1;
        }
    }
    // Blanking only replaced bytes with spaces; the result is
    // still valid UTF-8 because multi-byte sequences outside
    // literals were copied whole and inside literals became
    // spaces byte by byte. (A multi-byte sequence inside a
    // quoted identifier or a kept single-quoted pragma
    // name is copied whole too.)
    String::from_utf8(out).unwrap_or_default()
}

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

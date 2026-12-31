//! SQL text lexing shared by the transaction-control and pragma scans.

use super::{trim_sql, trim_sql_start};

/// Splits SQL into top-level statements for keyword
/// scanning: comments and string literals blanked (quoted
/// identifiers kept, so a quoted pragma name stays
/// visible), split on `;`, with `CREATE TRIGGER` bodies
/// removed — their `BEGIN`/`END` and inner statements are
/// not top-level transaction control.
pub(super) fn top_level_statements(sql: &str) -> Vec<String> {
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
pub(super) fn statement_words(statement: &str) -> impl Iterator<Item = &str> {
    statement
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
}

/// Strips a leading keyword (ASCII case-insensitive, whole
/// word) from `text`.
pub(super) fn strip_word<'a>(text: &'a str, keyword: &str) -> Option<&'a str> {
    let (word, rest) = take_word(text)?;
    word.eq_ignore_ascii_case(keyword).then_some(rest)
}

/// Takes one leading identifier word from `text`.
pub(super) fn take_word(text: &str) -> Option<(&str, &str)> {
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
/// exact, as in [`super::pragma::find_session_pragma`].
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

//! Irreversible and no-transaction markers, executable-SQL detection.

use super::{marker_error, trim_sql};
use crate::error::Result;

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
/// Returns [`crate::error::Error::InvalidIrreversibleMarker`] when a marker-like line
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

/// Whether the SQL carries the `-- relora:no-transaction` marker.
#[must_use]
pub fn has_no_transaction_marker(sql: &str) -> bool {
    // `trim_sql`, not `trim`: a BOM before the marker (a
    // file saved with one) must not hide it (audit6).
    sql.lines()
        .any(|line| trim_sql(line) == "-- relora:no-transaction")
}

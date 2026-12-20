//! Procedural macros for Relora.
//!
//! Provides the `Model` derive macro. In Phase 0 this is a placeholder
//! that passes the annotated item through unchanged; the real derive
//! (metadata, typed column constants, `NewX`/`UpdateX` types, Active
//! Record methods) arrives in Phase 2.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

extern crate proc_macro;

/// Derive macro for Relora models.
///
/// Phase 0 placeholder: expands to nothing, leaving the struct unchanged.
/// The full derive is implemented in Phase 2; do not rely on generated
/// items yet.
#[proc_macro_derive(Model, attributes(relora))]
pub fn derive_model(_input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    proc_macro::TokenStream::new()
}

/// Embeds paired migration files from a directory at compile time.
///
/// This is the implementation macro; prefer the `migrations!` wrappers
/// re-exported by `relora-migrate` and `relora`, which supply the
/// correct crate path:
///
/// ```ignore
/// let migrator = relora_migrate::Migrator::embedded(
///     relora_migrate::migrations!("./migrations"),
/// )?;
/// ```
///
/// The path is relative to the invoking crate's manifest directory,
/// or absolute. Files are paired and validated at compile time
/// (calendar-valid timestamp version, slug rules, matching up/down
/// names); contents are embedded with `include_str!`,
/// so editing a migration triggers a rebuild. Adding a brand-new file
/// may require touching a Rust source file for Cargo to re-run the
/// macro — a known limitation of compile-time directory reading.
#[proc_macro]
pub fn migrations(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    match expand_migrations(input) {
        Ok(tokens) => tokens,
        Err((message, span)) => {
            let mut tokens: proc_macro::TokenStream = format!("compile_error!({message:?})")
                .parse()
                .unwrap_or_else(|_| proc_macro::TokenStream::new());
            if let Some(span) = span {
                tokens = tokens
                    .into_iter()
                    .map(|mut tree| {
                        tree.set_span(span);
                        tree
                    })
                    .collect();
            }
            tokens
        }
    }
}

use std::fmt::Write as _;

type MigrationFiles = std::collections::BTreeMap<i64, (String, Option<String>, Option<String>)>;

fn read_migration_files(abs_dir: &std::path::Path) -> Result<MigrationFiles, String> {
    let entries = std::fs::read_dir(abs_dir)
        .map_err(|e| format!("migrations!: cannot read {}: {e}", abs_dir.display()))?;
    let mut by_version: MigrationFiles = std::collections::BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|e| format!("migrations!: {e}"))?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            if path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
            {
                return Err(format!(
                    "migrations!: non-UTF8 migration file name {}",
                    path.display()
                ));
            }
            continue;
        };
        let (stem, is_up) = if let Some(stem) = file_name.strip_suffix(".up.sql") {
            (stem, true)
        } else if let Some(stem) = file_name.strip_suffix(".down.sql") {
            (stem, false)
        } else if std::path::Path::new(file_name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
        {
            return Err(format!(
                "migrations!: invalid migration file name {file_name}"
            ));
        } else {
            continue;
        };
        let (version_str, name) = stem
            .split_once('_')
            .ok_or_else(|| format!("migrations!: invalid migration file name {file_name}"))?;
        if version_str.len() != 14 || !version_str.bytes().all(|b| b.is_ascii_digit()) {
            return Err(format!("migrations!: invalid version in {file_name}"));
        }
        let version: i64 = version_str
            .parse()
            .map_err(|_| format!("migrations!: invalid version in {file_name}"))?;
        // Calendar + slug validation at compile time (audit A2-M2),
        // mirroring relora-migrate's runtime rules.
        if !valid_timestamp_version(version) {
            return Err(format!(
                "migrations!: version {version} in {file_name} is not a valid UTC timestamp"
            ));
        }
        if !valid_slug(name) {
            return Err(format!(
                "migrations!: invalid migration name {name:?} in {file_name}:                  use lowercase letters, digits, and underscores, starting with a letter"
            ));
        }
        let slot = by_version
            .entry(version)
            .or_insert_with(|| (name.to_owned(), None, None));
        if slot.0 != name {
            return Err(format!("migrations!: duplicate version {version}"));
        }
        let target = if is_up { &mut slot.1 } else { &mut slot.2 };
        if target.is_some() {
            return Err(format!("migrations!: duplicate version {version}"));
        }
        *target = Some(file_name.to_owned());
    }
    Ok(by_version)
}

fn expand_migrations(
    input: proc_macro::TokenStream,
) -> Result<proc_macro::TokenStream, (String, Option<proc_macro::Span>)> {
    // Input: "<dir>" [, <crate path tokens>]
    // macro_rules wrappers pass the literal inside an invisible group.
    fn flatten(stream: proc_macro::TokenStream) -> Vec<proc_macro::TokenTree> {
        let mut out = Vec::new();
        for tree in stream {
            match tree {
                proc_macro::TokenTree::Group(group)
                    if group.delimiter() == proc_macro::Delimiter::None =>
                {
                    out.extend(flatten(group.stream()));
                }
                other => out.push(other),
            }
        }
        out
    }
    let mut trees = flatten(input).into_iter();
    let (dir_literal, span) = match trees.next() {
        Some(proc_macro::TokenTree::Literal(literal)) => (literal.to_string(), literal.span()),
        _ => {
            return Err((
                "migrations! expects a string literal directory path".to_owned(),
                None,
            ));
        }
    };
    let dir = parse_string_literal(&dir_literal).map_err(|message| (message, Some(span)))?;
    let rest: proc_macro::TokenStream = trees.collect::<Vec<_>>().into_iter().collect();
    let crate_path = {
        let text = rest.to_string();
        let text = text.trim().trim_start_matches(',').trim();
        if text.is_empty() {
            "::relora_migrate".to_owned()
        } else {
            text.replace(' ', "")
        }
    };
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR")
        .map_err(|_| ("CARGO_MANIFEST_DIR not set".to_owned(), Some(span)))?;
    // Path::join keeps an absolute `dir` absolute (audit A2-M2).
    let abs_dir = std::path::Path::new(&manifest_dir).join(&dir);
    let by_version = read_migration_files(&abs_dir).map_err(|m| (m, Some(span)))?;
    let mut items = String::new();
    for (version, (name, up, down)) in &by_version {
        let up = up.as_ref().ok_or_else(|| {
            (
                format!("migrations!: {version}_{name} missing .up.sql"),
                Some(span),
            )
        })?;
        let down = down.as_ref().ok_or_else(|| {
            (
                format!("migrations!: {version}_{name} missing .down.sql"),
                Some(span),
            )
        })?;
        // Embed by absolute path so relative and absolute directory
        // arguments both work.
        let up_path = abs_dir.join(up);
        let down_path = abs_dir.join(down);
        let _ = write!(
            items,
            "{crate_path}::EmbeddedMigration {{ version: {version}, name: {name:?}, \
             up_sql: include_str!({:?}), down_sql: include_str!({:?}) }},",
            up_path.to_string_lossy(),
            down_path.to_string_lossy()
        );
    }
    format!("&[{items}]").parse().map_err(|_| {
        (
            "migrations!: failed to generate code".to_owned(),
            Some(span),
        )
    })
}

/// Calendar-valid `YYYYMMDDHHMMSS` check, mirroring
/// `relora_migrate::validate_version`.
fn valid_timestamp_version(version: i64) -> bool {
    if !(10_000_000_000_000..=99_999_999_999_999).contains(&version) {
        return false;
    }
    let second = version % 100;
    let minute = (version / 100) % 100;
    let hour = (version / 10_000) % 100;
    let day = (version / 1_000_000) % 100;
    let month = (version / 100_000_000) % 100;
    let year = version / 10_000_000_000;
    if hour > 23 || minute > 59 || second > 59 || !(1..=12).contains(&month) {
        return false;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return false,
    };
    (1..=days_in_month).contains(&day)
}

/// Slug check mirroring `relora_migrate::validate_name`.
fn valid_slug(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Parses a Rust string literal (plain, escaped, or raw) to its value.
fn parse_string_literal(literal: &str) -> Result<String, String> {
    let invalid = || "migrations! path must be a string literal".to_owned();
    if let Some(rest) = literal.strip_prefix('r') {
        // Raw string: r"..." or r#"..."# etc.
        let hashes = rest.bytes().take_while(|b| *b == b'#').count();
        let rest = &rest[hashes..];
        let Some(body) = rest.strip_prefix('"') else {
            return Err(invalid());
        };
        let terminator = format!("\"{}", "#".repeat(hashes));
        let Some(body) = body.strip_suffix(&terminator) else {
            return Err(invalid());
        };
        return Ok(body.to_owned());
    }
    let Some(body) = literal.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return Err(invalid());
    };
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('0') => out.push('\0'),
            Some('\\') => out.push('\\'),
            Some('"') => out.push('"'),
            Some('\'') => out.push('\''),
            Some('u') => {
                // \u{XXXXXX}
                let mut hex = String::new();
                let mut closed = false;
                for next in chars.by_ref() {
                    match next {
                        '{' if hex.is_empty() => {}
                        '}' => {
                            closed = true;
                            break;
                        }
                        _ => hex.push(next),
                    }
                }
                let code = u32::from_str_radix(&hex, 16).map_err(|_| invalid())?;
                if !closed {
                    return Err(invalid());
                }
                out.push(char::from_u32(code).ok_or_else(invalid)?);
            }
            // Line continuation: backslash + newline + leading ws.
            Some('\n') => {
                for next in chars.by_ref() {
                    if !next.is_whitespace() {
                        out.push(next);
                        break;
                    }
                }
            }
            _ => return Err(invalid()),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_calendar_and_slug() {
        assert!(valid_timestamp_version(20_261_220_220_000));
        assert!(valid_timestamp_version(20_240_229_235_959));
        assert!(!valid_timestamp_version(20_261_320_220_000)); // month 13
        assert!(!valid_timestamp_version(20_230_229_120_000)); // Feb 29
        assert!(valid_slug("create_users2"));
        assert!(!valid_slug("BadName"));
        assert!(!valid_slug("create-users"));
        assert!(!valid_slug(""));
    }

    #[test]
    fn parses_string_literals() {
        assert_eq!(
            parse_string_literal("\"./migrations\"").unwrap(),
            "./migrations"
        );
        assert_eq!(
            parse_string_literal(r#""C:\\migrations""#).unwrap(),
            "C:\\migrations"
        );
        assert_eq!(
            parse_string_literal("r#\"/abs/path\"#").unwrap(),
            "/abs/path"
        );
        assert_eq!(parse_string_literal("\"a\\u{62}c\"").unwrap(), "abc");
        assert!(parse_string_literal("123").is_err());
    }
}

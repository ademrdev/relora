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
/// The path is relative to the invoking crate's manifest directory.
/// Files are paired and validated at compile time (timestamp version,
/// matching up/down names); contents are embedded with `include_str!`,
/// so editing a migration triggers a rebuild. Adding a brand-new file
/// may require touching a Rust source file for Cargo to re-run the
/// macro — a known limitation of compile-time directory reading.
#[proc_macro]
pub fn migrations(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    match expand_migrations(input) {
        Ok(tokens) => tokens,
        Err(message) => format!("compile_error!({message:?})")
            .parse()
            .unwrap_or_else(|_| proc_macro::TokenStream::new()),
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
        let slot = by_version
            .entry(version)
            .or_insert_with(|| (name.to_owned(), None, None));
        if slot.0 != name {
            return Err(format!("migrations!: duplicate version {version}"));
        }
        if is_up {
            slot.1 = Some(file_name.to_owned());
        } else {
            slot.2 = Some(file_name.to_owned());
        }
    }
    Ok(by_version)
}

fn expand_migrations(input: proc_macro::TokenStream) -> Result<proc_macro::TokenStream, String> {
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
    let dir_literal = match trees.next() {
        Some(proc_macro::TokenTree::Literal(literal)) => literal.to_string(),
        _ => return Err("migrations! expects a string literal directory path".to_owned()),
    };
    let dir = dir_literal
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or("migrations! path must be a plain string literal")?
        .to_owned();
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
    let manifest_dir =
        std::env::var("CARGO_MANIFEST_DIR").map_err(|_| "CARGO_MANIFEST_DIR not set".to_owned())?;
    let abs_dir = std::path::Path::new(&manifest_dir).join(&dir);
    let by_version = read_migration_files(&abs_dir)?;
    let mut items = String::new();
    for (version, (name, up, down)) in &by_version {
        let up = up
            .as_ref()
            .ok_or_else(|| format!("migrations!: {version}_{name} missing .up.sql"))?;
        let down = down
            .as_ref()
            .ok_or_else(|| format!("migrations!: {version}_{name} missing .down.sql"))?;
        let _ = write!(
            items,
            "{crate_path}::EmbeddedMigration {{ version: {version}, name: {name:?}, \
             up_sql: include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/\", {dir:?}, \"/\", {up:?})), \
             down_sql: include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/\", {dir:?}, \"/\", {down:?})) }},"
        );
    }
    format!("&[{items}]")
        .parse()
        .map_err(|_| "migrations!: failed to generate code".to_owned())
}

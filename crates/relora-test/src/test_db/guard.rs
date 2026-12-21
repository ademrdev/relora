//! Test-database safety guard and schema-name helpers
//! (split from `test_db.rs`).

use std::sync::atomic::{AtomicU64, Ordering};

use crate::error::{Error, Result};

/// Resolves the URL: explicit builder value, then
/// `RELORA_TEST_DATABASE_URL`. `DATABASE_URL` is deliberately
/// never consulted — it may point at a real application database.
/// Empty or whitespace-only values count as unset.
pub(crate) fn resolve_url(explicit: Option<String>) -> Result<String> {
    let candidates = [explicit, std::env::var("RELORA_TEST_DATABASE_URL").ok()];
    candidates
        .into_iter()
        .flatten()
        .find(|url| !url.trim().is_empty())
        .ok_or(Error::MissingDatabaseUrl)
}

/// `true` when a database name has a `test` token: split on
/// non-alphanumeric/underscore boundaries, a segment must equal
/// `test`, start with `test_`, or end with `_test`
/// (case-insensitive). Substring matches like `latest`,
/// `contest`, or `testing` do not count. Only pure-ASCII
/// segments count: a segment containing non-ASCII characters
/// (e.g. `test_é`, `é_test`) never satisfies the guard, so
/// lookalike Unicode names cannot slip through.
pub(crate) fn has_test_token(name: &str) -> bool {
    name.to_ascii_lowercase()
        // Split on ASCII boundaries only: a non-ASCII character
        // stays inside its segment (making it non-ASCII, hence
        // ineligible) instead of acting as a separator that
        // could leave a bare `test_` segment behind.
        .split(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && c != '_')
        .any(|segment| {
            segment.is_ascii()
                && (segment == "test" || segment.starts_with("test_") || segment.ends_with("_test"))
        })
}

/// The non-test-database guard. Pure and connection-free so it is
/// unit-testable and refuses before anything is touched.
pub(crate) fn check_guard(database: Option<&str>, allow_unsafe: bool) -> Result<()> {
    if allow_unsafe {
        return Ok(());
    }
    match database {
        Some(name) if has_test_token(name) => Ok(()),
        other => Err(Error::UnsafeDatabase {
            database: other.map(ToOwned::to_owned),
        }),
    }
}

/// Validates a caller-chosen schema name. Reserved names are
/// rejected case-insensitively: `PUBLIC`, `Pg_Catalog`, and
/// `PG_temp` are refused just like their lowercase forms, even
/// though quoted identifiers would technically be distinct —
/// nobody choosing `PUBLIC` for a test schema means a schema
/// distinct from `public`.
pub(crate) fn validate_schema_name(name: &str) -> Result<String> {
    let lower = name.to_ascii_lowercase();
    let reserved = matches!(
        lower.as_str(),
        "public" | "information_schema" | "pg_catalog"
    ) || lower.starts_with("pg_");
    if reserved || name.len() > 63 || relora_core::sql::quote_ident(name).is_err() {
        return Err(Error::InvalidIdentifier(name.to_owned()));
    }
    Ok(name.to_owned())
}

/// `relora_test_<pid>_<counter>_<random hex>`, always a valid
/// identifier within Postgres' 63-byte limit.
pub(crate) fn generate_schema_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "relora_test_{}_{}_{}",
        std::process::id(),
        counter,
        crate::factory::unique_suffix(counter)
            .split('_')
            .next_back()
            .unwrap_or("0")
    )
}

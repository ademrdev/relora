//! Backend selection and connection: URL routing, SQLite URL
//! handling, and read-only forcing for inspection commands.

use super::resolve_url;
use crate::args::MigrateArgs;

/// A connected pool for either backend, chosen by URL scheme.
pub(super) enum Pool {
    /// Postgres pool.
    #[cfg(feature = "postgres")]
    Postgres(sqlx::PgPool),
    /// SQLite pool (via `relora-sqlite` defaults: WAL,
    /// `foreign_keys` on, create-if-missing).
    #[cfg(feature = "sqlite")]
    Sqlite(sqlx::SqlitePool),
}

/// Whether a database URL targets SQLite: an explicit
/// `sqlite:` scheme (any letter case), or a bare path ending
/// in a SQLite file extension — ignoring any query string,
/// so `app.db?mode=ro` and `APP.DB?mode=rwc` route to SQLite
/// while `postgres://host/app.db` stays Postgres.
/// Everything else is treated as Postgres, as before.
pub(super) fn is_sqlite_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
        return false;
    }
    if lower.starts_with("sqlite:") {
        return true;
    }
    let path = lower.split(['?', '#']).next().unwrap_or_default();
    // Audit4 low: encoded in-memory spellings
    // (`%3Amemory%3A`, `file::memory:`) route to SQLite too.
    is_memory_filename(path)
        || [".db", ".sqlite", ".sqlite3"]
            .iter()
            .any(|ext| path.ends_with(ext))
}

/// Percent-decodes `%XX` sequences (invalid ones stay
/// literal); with `form`, `+` also decodes to a space —
/// matching how sqlx decodes filenames and query
/// parameters, so encoded spellings cannot slip past the
/// checks below.
fn percent_decode(text: &str, form: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(high * 16 + low);
            i += 3;
        } else if form && bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether a filename (no scheme/query) spells an
/// in-memory database once percent-decoded: exactly
/// `:memory:` or `file::memory:` (the `file:` scheme is
/// case-insensitive) — the same forms `relora-sqlite`
/// recognizes. A path merely ending in `:memory:` is a
/// file in a directory, not in-memory.
fn is_memory_filename(filename: &str) -> bool {
    let decoded = percent_decode(filename, false);
    if decoded == ":memory:" {
        return true;
    }
    decoded
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
        && &decoded[5..] == ":memory:"
}

pub(super) async fn connect(args: &MigrateArgs) -> Result<Pool, String> {
    connect_access(args, false).await
}

/// Read-only connect for `status`/`validate`: inspecting a
/// database must never create its file or convert its
/// journal mode to WAL. SQLite URLs are forced to
/// `mode=ro` (an in-memory URL is left alone — there is no
/// file to protect); a missing file is an error.
pub(super) async fn connect_read_only(args: &MigrateArgs) -> Result<Pool, String> {
    connect_access(args, true).await
}

#[cfg_attr(
    not(any(feature = "postgres", feature = "sqlite")),
    allow(clippy::unused_async)
)]
async fn connect_access(args: &MigrateArgs, read_only: bool) -> Result<Pool, String> {
    let url = resolve_url(args.database_url.as_deref())?;
    if is_sqlite_url(&url) {
        #[cfg(not(feature = "sqlite"))]
        {
            let _ = read_only;
            return Err(
                "this relora build has no SQLite support (built without the sqlite feature)"
                    .to_owned(),
            );
        }
        #[cfg(feature = "sqlite")]
        let db = if read_only {
            // An in-memory database has no file to protect
            // and `read_only` options contradict it in
            // `relora-sqlite`, so leave it alone (audit4
            // low: encoded spellings included).
            let options = relora_sqlite::DatabaseOptions {
                max_connections: 1,
                wal: false,
                create_if_missing: false,
                read_only: !is_in_memory_sqlite_url(&url),
                ..relora_sqlite::DatabaseOptions::default()
            };
            relora_sqlite::Database::connect_with(&force_read_only_url(&url), options).await
        } else {
            relora_sqlite::Database::connect(&url).await
        }
        .map_err(|_| "failed to connect to database (check --database-url)".to_owned())?;
        #[cfg(feature = "sqlite")]
        return Ok(Pool::Sqlite(db.pool().clone()));
    }
    #[cfg(not(feature = "postgres"))]
    {
        Err(
            "this relora build has no Postgres support (built without the postgres feature)"
                .to_owned(),
        )
    }
    #[cfg(feature = "postgres")]
    {
        sqlx::PgPool::connect(&url)
            .await
            .map(Pool::Postgres)
            .map_err(|_| "failed to connect to database (check --database-url)".to_owned())
    }
}

/// Whether a SQLite URL spells an in-memory database in
/// any form sqlx/SQLite would decode to one:
/// percent-encoded `:memory:` / `file::memory:` filenames
/// and an encoded `mode=memory` parameter (audit4 low).
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
fn is_in_memory_sqlite_url(url: &str) -> bool {
    let (path, query) = match url.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (url, None),
    };
    let filename = path
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("sqlite:"))
        .map_or(path, |_| &path[7..]);
    let filename = filename.strip_prefix("//").unwrap_or(filename);
    is_memory_filename(filename)
        || query.is_some_and(|query| {
            query.split('&').any(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                percent_decode(key, true) == "mode" && percent_decode(value, true) == "memory"
            })
        })
}

/// Rewrites a SQLite URL to `mode=ro`, preserving other
/// parameters, so read-only commands cannot create or
/// convert the file even when the URL says `mode=rwc`.
/// In-memory URLs pass through unchanged (appending
/// `mode=ro` would contradict/duplicate their mode).
#[cfg_attr(not(feature = "sqlite"), allow(dead_code))]
pub(super) fn force_read_only_url(url: &str) -> String {
    if is_in_memory_sqlite_url(url) {
        return url.to_owned();
    }
    let (path, query) = match url.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (url, None),
    };
    let mut params: Vec<String> = query.map_or_default(|query| {
        query
            .split('&')
            .filter(|pair| !pair.is_empty())
            // Strip any `mode=` (encoded key included) so
            // the forced `mode=ro` never duplicates it.
            .filter(|pair| {
                percent_decode(pair.split_once('=').map_or(pair, |(key, _)| key), true) != "mode"
            })
            .map(str::to_owned)
            .collect()
    });
    params.push("mode=ro".to_owned());
    format!("{path}?{}", params.join("&"))
}

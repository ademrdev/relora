//! Command implementations for `relora migrate ...` and
//! `relora check`.

use std::path::Path;

use relora_migrate::{Migrator, MigratorOptions};

#[cfg(feature = "postgres")]
use crate::args::CheckFormat;
use crate::args::{CheckArgs, Command, MigrateArgs};
#[cfg(feature = "postgres")]
use crate::output::out_text;
use crate::output::{err_line, out_line};

/// Executes a parsed command, returning the process exit code
/// (`0`, or `1` for `check` drift). Errors are display-ready
/// messages that never contain the database URL or credentials;
/// the caller maps them to exit `2` for `check`, `1` otherwise.
#[cfg_attr(
    not(any(feature = "postgres", feature = "sqlite")),
    allow(unused_variables)
)]
pub async fn execute(command: Command) -> Result<u8, String> {
    match command {
        Command::Check { args } => check(&args).await,
        Command::New { args, name } => new_migration(&args.dir, &name).map(|()| 0),
        Command::Run { args } => {
            let migrator = load(&args)?;
            let pool = connect(&args).await?;
            let report: relora_migrate::RunReport = match &pool {
                #[cfg(feature = "postgres")]
                Pool::Postgres(pool) => migrator.run(pool).await,
                #[cfg(feature = "sqlite")]
                Pool::Sqlite(pool) => migrator.run_sqlite(pool).await,
                #[cfg(not(any(feature = "postgres", feature = "sqlite")))]
                _ => Err(relora_migrate::Error::InvalidOptions {
                    message: "no backend compiled in".to_owned(),
                }),
            }
            .map_err(|e| e.to_string())?;
            if report.applied.is_empty() {
                out_line("no pending migrations")?;
            }
            for applied in &report.applied {
                out_line(&format!("applied {}_{}", applied.version, applied.name))?;
            }
            Ok(0)
        }
        Command::Revert { args, steps } => {
            let migrator = load(&args)?;
            let pool = connect(&args).await?;
            let report: relora_migrate::RevertReport = match &pool {
                #[cfg(feature = "postgres")]
                Pool::Postgres(pool) => migrator.revert(pool, steps).await,
                #[cfg(feature = "sqlite")]
                Pool::Sqlite(pool) => migrator.revert_sqlite(pool, steps).await,
                #[cfg(not(any(feature = "postgres", feature = "sqlite")))]
                _ => Err(relora_migrate::Error::InvalidOptions {
                    message: "no backend compiled in".to_owned(),
                }),
            }
            .map_err(|e| e.to_string())?;
            if report.reverted.is_empty() {
                out_line("nothing to revert")?;
            }
            for reverted in &report.reverted {
                out_line(&format!("reverted {}_{}", reverted.version, reverted.name))?;
            }
            if report.reverted.len() < report.requested {
                out_line(&format!(
                    "note: requested {} step(s), only {} applied migration(s) existed",
                    report.requested,
                    report.reverted.len()
                ))?;
            }
            Ok(0)
        }
        Command::Status { args } => status_cmd(&args).await,
        Command::Validate { args } => validate_cmd(&args).await,
        Command::Repair {
            args,
            reason,
            version,
        } => repair(&args, &reason, version).await,
    }
}

/// `relora migrate status` (read-only connect).
#[cfg_attr(
    not(any(feature = "postgres", feature = "sqlite")),
    allow(unused_variables)
)]
async fn status_cmd(args: &MigrateArgs) -> Result<u8, String> {
    let migrator = load(args)?;
    let pool = connect_read_only(args).await?;
    let status: relora_migrate::Status = match &pool {
        #[cfg(feature = "postgres")]
        Pool::Postgres(pool) => migrator.status(pool).await,
        #[cfg(feature = "sqlite")]
        Pool::Sqlite(pool) => migrator.status_sqlite(pool).await,
        #[cfg(not(any(feature = "postgres", feature = "sqlite")))]
        _ => Err(relora_migrate::Error::InvalidOptions {
            message: "no backend compiled in".to_owned(),
        }),
    }
    .map_err(|e| e.to_string())?;
    for applied in &status.applied {
        let mark = if applied.success { "applied" } else { "FAILED" };
        out_line(&format!("{mark}  {}_{}", applied.version, applied.name))?;
    }
    for pending in &status.pending {
        out_line(&format!("pending  {}", pending.id()))?;
    }
    if status.applied.is_empty() && status.pending.is_empty() {
        out_line("no migrations")?;
    }
    Ok(0)
}

/// `relora migrate validate` (read-only connect).
#[cfg_attr(
    not(any(feature = "postgres", feature = "sqlite")),
    allow(unused_variables)
)]
async fn validate_cmd(args: &MigrateArgs) -> Result<u8, String> {
    let migrator = load(args)?;
    let pool = connect_read_only(args).await?;
    let report: relora_migrate::ValidationReport = match &pool {
        #[cfg(feature = "postgres")]
        Pool::Postgres(pool) => migrator.validate(pool).await,
        #[cfg(feature = "sqlite")]
        Pool::Sqlite(pool) => migrator.validate_sqlite(pool).await,
        #[cfg(not(any(feature = "postgres", feature = "sqlite")))]
        _ => Err(relora_migrate::Error::InvalidOptions {
            message: "no backend compiled in".to_owned(),
        }),
    }
    .map_err(|e| e.to_string())?;
    if report.is_valid() {
        out_line(&format!(
            "valid: {} applied, {} pending",
            report.applied_count, report.pending_count
        ))?;
        Ok(0)
    } else {
        for issue in &report.issues {
            err_line(&format!("invalid: {issue}"));
        }
        Err(format!("{} validation issue(s)", report.issues.len()))
    }
}

/// `relora migrate repair`.
#[cfg_attr(
    not(any(feature = "postgres", feature = "sqlite")),
    allow(unused_variables)
)]
async fn repair(args: &MigrateArgs, reason: &str, version: Option<i64>) -> Result<u8, String> {
    let migrator = load(args)?;
    let pool = connect(args).await?;
    let outcomes: Vec<relora_migrate::RepairOutcome> = match &pool {
        #[cfg(feature = "postgres")]
        Pool::Postgres(pool) => migrator.repair(pool, version, reason).await,
        #[cfg(feature = "sqlite")]
        Pool::Sqlite(pool) => migrator.repair_sqlite(pool, version, reason).await,
        #[cfg(not(any(feature = "postgres", feature = "sqlite")))]
        _ => Err(relora_migrate::Error::InvalidOptions {
            message: "no backend compiled in".to_owned(),
        }),
    }
    .map_err(|e| e.to_string())?;
    if outcomes.is_empty() {
        out_line("nothing to repair")?;
    }
    for outcome in &outcomes {
        out_line(&format!(
            "repaired {}_{}: checksum {} -> {}",
            outcome.version, outcome.name, outcome.old_checksum, outcome.new_checksum
        ))?;
        if outcome.was_dirty {
            err_line(&format!(
                "warning: {}_{} was dirty and is now marked applied; if it was a failed no-transaction revert, its down SQL may already have executed — verify the schema matches the applied state",
                outcome.version, outcome.name
            ));
        }
    }
    Ok(0)
}

/// `relora check`: manifest file vs live schema. Returns the
/// report exit code (`0` ok / `1` drift); any failure to run
/// the check is an `Err` (exit `2` in `main`). The report goes
/// to stdout in both formats; the database URL is never
/// printed.
#[cfg_attr(
    not(feature = "postgres"),
    allow(clippy::unused_async, clippy::needless_return)
)]
async fn check(args: &CheckArgs) -> Result<u8, String> {
    #[cfg(not(feature = "postgres"))]
    {
        let _ = args;
        return Err(
            "relora check is Postgres-only and this build has no Postgres support \
             (built without the postgres feature)"
                .to_owned(),
        );
    }
    #[cfg(feature = "postgres")]
    {
        check_postgres(args).await
    }
}

#[cfg(feature = "postgres")]
async fn check_postgres(args: &CheckArgs) -> Result<u8, String> {
    let text = read_manifest(&args.manifest)?;
    let manifest = relora_core::SchemaManifest::from_json(&text).map_err(|e| e.to_string())?;
    let url = resolve_url(args.database_url.as_deref())?;
    if is_sqlite_url(&url) {
        return Err("relora check is Postgres-only in this release; \
             SQLite schema-drift checking is not supported yet"
            .to_owned());
    }
    let db = relora_postgres::Database::connect(&url)
        .await
        .map_err(|_| "failed to connect to database (check --database-url)".to_owned())?;
    let report = relora_postgres::check_schema(&db, &manifest, &args.schema)
        .await
        .map_err(|e| e.to_string())?;
    // Broken pipe keeps the report's exit code (see
    // `output`); other write failures are check failures.
    match args.format {
        CheckFormat::Text => out_text(&report.render_text())?,
        CheckFormat::Json => out_line(&report.to_json())?,
    }
    u8::try_from(report.exit_code())
        .map_err(|_| "internal error: invalid report exit code".to_owned())
}

/// Reads the manifest file with a size cap (audit LOW):
/// the file is checked against
/// [`relora_core::MAX_MANIFEST_BYTES`] by metadata and read
/// through a limited reader, so an oversized file is
/// rejected without loading it into memory.
#[cfg(feature = "postgres")]
fn read_manifest(path: &Path) -> Result<String, String> {
    use std::io::Read as _;
    let cap = relora_core::MAX_MANIFEST_BYTES;
    let metadata = std::fs::metadata(path)
        .map_err(|e| format!("cannot read manifest {}: {e}", path.display()))?;
    if metadata.len() > cap as u64 {
        return Err(format!(
            "manifest {} is {} bytes, over the {cap}-byte limit",
            path.display(),
            metadata.len()
        ));
    }
    let file = std::fs::File::open(path)
        .map_err(|e| format!("cannot read manifest {}: {e}", path.display()))?;
    let mut text = String::new();
    file.take(cap as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("cannot read manifest {}: {e}", path.display()))?;
    if text.len() > cap {
        return Err(format!(
            "manifest {} is over the {cap}-byte limit",
            path.display()
        ));
    }
    Ok(text)
}

fn resolve_url(flag: Option<&str>) -> Result<String, String> {
    flag.map(str::to_owned)
        .or_else(|| std::env::var("DATABASE_URL").ok())
        .ok_or_else(|| "no database URL: pass --database-url or set DATABASE_URL".to_owned())
}

fn load(args: &MigrateArgs) -> Result<Migrator, String> {
    let options = MigratorOptions {
        allow_out_of_order: args.allow_out_of_order,
        ..MigratorOptions::default()
    };
    Migrator::from_dir(&args.dir)
        .map(|m| m.with_options(options))
        .map_err(|e| e.to_string())
}

/// A connected pool for either backend, chosen by URL scheme.
enum Pool {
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
fn is_sqlite_url(url: &str) -> bool {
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

async fn connect(args: &MigrateArgs) -> Result<Pool, String> {
    connect_access(args, false).await
}

/// Read-only connect for `status`/`validate`: inspecting a
/// database must never create its file or convert its
/// journal mode to WAL. SQLite URLs are forced to
/// `mode=ro` (an in-memory URL is left alone — there is no
/// file to protect); a missing file is an error.
async fn connect_read_only(args: &MigrateArgs) -> Result<Pool, String> {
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
fn force_read_only_url(url: &str) -> String {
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

/// Creates a new paired migration with the current UTC timestamp.
fn new_migration(dir: &Path, name: &str) -> Result<(), String> {
    relora_migrate::validate_name(name).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let version = relora_migrate::current_version();
    let (up_path, down_path) = relora_migrate::new_migration_paths(dir, version, name);
    if up_path.exists() || down_path.exists() {
        return Err(format!(
            "migration {version}_{name} already exists; wait a second and retry"
        ));
    }
    let up = format!(
        "-- Migration: {name}\n\
         -- Write forward SQL here.\n\
         -- Until then this file fails validation on purpose: an\n\
         -- empty/comment-only up must never apply as a no-op.\n"
    );
    // NOTE: the template must not contain the literal irreversible
    // marker, or every scaffolded migration would be born irreversible
    // (audit H1). The marker is spelled with spaces around the colon.
    let down = format!(
        "-- Revert: {name}\n\
         -- Write reverse SQL here, or replace this file with a single\n\
         -- marker line: relora : irreversible <reason> (remove the\n\
         -- spaces around the colon and prefix it with two dashes).\n\
         -- Until then this file fails validation on purpose: an\n\
         -- empty/comment-only down must never revert as a no-op.\n"
    );
    std::fs::write(&up_path, up).map_err(|e| format!("cannot write {}: {e}", up_path.display()))?;
    std::fs::write(&down_path, down)
        .map_err(|e| format!("cannot write {}: {e}", down_path.display()))?;
    out_line(&format!("created {}", up_path.display()))?;
    out_line(&format!("created {}", down_path.display()))?;
    out_line(
        "warning: templates are not valid migrations yet; write the up SQL and \
         down SQL (or the exact irreversible marker) before running",
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_url_detection() {
        assert!(is_sqlite_url("sqlite:app.db"));
        assert!(is_sqlite_url("sqlite:///abs/path.db"));
        assert!(is_sqlite_url("sqlite::memory:"));
        assert!(is_sqlite_url("app.db"));
        assert!(is_sqlite_url("data.SQLITE3"));
        assert!(!is_sqlite_url("postgres://localhost/app"));
        assert!(!is_sqlite_url("postgresql://localhost/app.db"));
        // M3: query strings and scheme case do not break routing.
        assert!(is_sqlite_url("app.db?mode=ro"));
        assert!(is_sqlite_url("APP.DB?mode=rwc"));
        assert!(is_sqlite_url("SQLITE:app.db"));
        assert!(is_sqlite_url("Sqlite://app.db?cache=shared"));
        assert!(!is_sqlite_url("POSTGRES://localhost/app.db"));
        assert!(!is_sqlite_url("postgres://localhost/app?sslmode=require"));
        // Audit4 low: encoded in-memory spellings route too.
        assert!(is_sqlite_url(":memory:"));
        assert!(is_sqlite_url("%3Amemory%3A"));
        assert!(is_sqlite_url("file::memory:"));
        assert!(is_sqlite_url("file:%3Amemory%3A?cache=shared"));
    }

    #[test]
    fn force_read_only_url_rewrites_mode() {
        assert_eq!(force_read_only_url("app.db"), "app.db?mode=ro");
        assert_eq!(
            force_read_only_url("sqlite:app.db?mode=rwc"),
            "sqlite:app.db?mode=ro"
        );
        assert_eq!(
            force_read_only_url("sqlite:app.db?cache=shared&mode=rw"),
            "sqlite:app.db?cache=shared&mode=ro"
        );
        assert_eq!(force_read_only_url("sqlite::memory:"), "sqlite::memory:");
        assert_eq!(
            force_read_only_url("sqlite:x?mode=memory"),
            "sqlite:x?mode=memory"
        );
        // Audit4 low: encoded in-memory spellings pass
        // through unchanged instead of gaining a
        // contradicting/duplicated `mode=ro`.
        for url in [
            "sqlite:%3Amemory%3A",
            "sqlite:file::memory:",
            "sqlite:file:%3Amemory%3A?cache=shared",
            "sqlite:%66ile%3A%3Amemory%3A",
            "sqlite:x?mode=%6Demory",
            "sqlite:x?%6Dode=memory&cache=shared",
            "%3Amemory%3A",
        ] {
            assert_eq!(force_read_only_url(url), url, "{url}");
        }
        // An encoded `mode=` key is stripped like a plain
        // one, and a filename merely ending in `:memory:`
        // is a file that still gets forced read-only.
        assert_eq!(
            force_read_only_url("sqlite:app.db?%6Dode=rwc"),
            "sqlite:app.db?mode=ro"
        );
        assert_eq!(
            force_read_only_url("sqlite:dir/:memory:"),
            "sqlite:dir/:memory:?mode=ro"
        );
    }

    /// H1 regression: a scaffolded migration must not be irreversible,
    /// and after writing real down SQL it loads as revertible.
    #[test]
    fn scaffolded_migration_is_not_irreversible() {
        let dir = std::env::temp_dir().join(format!("relora-cli-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        new_migration(&dir, "create_users").unwrap();
        let entries: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(entries.len(), 2);
        let down_path = entries
            .iter()
            .find(|p| p.to_string_lossy().ends_with(".down.sql"))
            .unwrap();
        let template = std::fs::read_to_string(down_path).unwrap();
        assert_eq!(relora_migrate::irreversible_reason(&template), None);
        // A2-H2: untouched template must fail validation, not load
        // as a silent no-op revert.
        assert!(relora_migrate::Migrator::from_dir(&dir).is_err());
        // A3-H1: filling only the down still fails (empty up).
        std::fs::write(down_path, format!("{template}DROP TABLE users;\n")).unwrap();
        assert!(relora_migrate::Migrator::from_dir(&dir).is_err());
        // Filling only the up still fails (empty down).
        let up_path = entries
            .iter()
            .find(|p| p.to_string_lossy().ends_with(".up.sql"))
            .unwrap();
        let up_template = std::fs::read_to_string(up_path).unwrap();
        std::fs::write(
            up_path,
            format!("{up_template}CREATE TABLE users (id int);\n"),
        )
        .unwrap();
        std::fs::write(down_path, &template).unwrap();
        assert!(relora_migrate::Migrator::from_dir(&dir).is_err());
        // Both filled loads as revertible.
        std::fs::write(down_path, format!("{template}DROP TABLE users;\n")).unwrap();
        let migrator = relora_migrate::Migrator::from_dir(&dir).unwrap();
        assert_eq!(migrator.migrations()[0].irreversible_reason(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

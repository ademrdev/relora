//! Command implementations for `relora migrate ...` and
//! `relora check`.

use std::path::Path;

use relora_migrate::{Migrator, MigratorOptions};

use crate::args::{CheckArgs, CheckFormat, Command, MigrateArgs};
use crate::output::{err_line, out_line, out_text};

/// Executes a parsed command, returning the process exit code
/// (`0`, or `1` for `check` drift). Errors are display-ready
/// messages that never contain the database URL or credentials;
/// the caller maps them to exit `2` for `check`, `1` otherwise.
pub async fn execute(command: Command) -> Result<u8, String> {
    match command {
        Command::Check { args } => check(&args).await,
        Command::New { args, name } => new_migration(&args.dir, &name).map(|()| 0),
        Command::Run { args } => {
            let migrator = load(&args)?;
            let pool = connect(&args).await?;
            let report = migrator.run(&pool).await.map_err(|e| e.to_string())?;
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
            let report = migrator
                .revert(&pool, steps)
                .await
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
        Command::Status { args } => {
            let migrator = load(&args)?;
            let pool = connect(&args).await?;
            let status = migrator.status(&pool).await.map_err(|e| e.to_string())?;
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
        Command::Validate { args } => {
            let migrator = load(&args)?;
            let pool = connect(&args).await?;
            let report = migrator.validate(&pool).await.map_err(|e| e.to_string())?;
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
        Command::Repair {
            args,
            reason,
            version,
        } => repair(&args, &reason, version).await,
    }
}

/// `relora migrate repair`.
async fn repair(args: &MigrateArgs, reason: &str, version: Option<i64>) -> Result<u8, String> {
    let migrator = load(args)?;
    let pool = connect(args).await?;
    let outcomes = migrator
        .repair(&pool, version, reason)
        .await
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
async fn check(args: &CheckArgs) -> Result<u8, String> {
    let text = read_manifest(&args.manifest)?;
    let manifest = relora_core::SchemaManifest::from_json(&text).map_err(|e| e.to_string())?;
    let url = resolve_url(args.database_url.as_deref())?;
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

async fn connect(args: &MigrateArgs) -> Result<sqlx::PgPool, String> {
    let url = resolve_url(args.database_url.as_deref())?;
    sqlx::PgPool::connect(&url)
        .await
        .map_err(|_| "failed to connect to database (check --database-url)".to_owned())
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

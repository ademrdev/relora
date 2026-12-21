//! Versioned SQL migration runner for Postgres: checksum validation,
//! advisory locking, and transactional execution.
//!
//! Migrations are paired SQL files named
//! `<version>_<name>.up.sql` / `<version>_<name>.down.sql` with a UTC
//! timestamp version. The down file is required, or must contain an
//! explicit `-- relora:irreversible <reason>` marker. Either file may
//! opt out of transactional execution with `-- relora:no-transaction`
//! (for example `CREATE INDEX CONCURRENTLY`).
//!
//! # Example
//!
//! ```no_run
//! use std::path::Path;
//!
//! use relora_migrate::Migrator;
//!
//! # fn load() -> Result<Migrator, relora_migrate::Error> {
//! let migrator = Migrator::from_dir(Path::new("./migrations"))?;
//! # Ok(migrator)
//! # }
//! ```
//!
//! Then `migrator.run(&pg_pool).await` on Postgres
//! (`postgres` feature) or `migrator.run_sqlite(&sqlite_pool).await`
//! on SQLite (`sqlite` feature). Both features are on by
//! default; a SQLite-only build
//! (`--no-default-features --features sqlite`) compiles no
//! Postgres driver, and vice versa.
//!
//! # Safety model
//!
//! - An advisory lock (with timeout) serializes migrators, on a
//!   connection detached from the pool so it is never returned while
//!   holding the lock; cancellation terminates the locked session.
//!   Session locks require a direct connection or `PgBouncer` in
//!   session-pooling mode — not transaction pooling.
//! - Checksums of applied migrations are validated before anything
//!   runs; editing an applied migration is a hard error.
//! - One transaction per migration by default; failure rolls back
//!   that migration and stops the run.
//! - Out-of-order pending migrations are an error unless explicitly
//!   allowed.
//! - Applied migrations missing from the source are an error.
//! - Repair requires an explicit reason and records it.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

#[cfg(feature = "postgres")]
mod db;
mod error;
mod error_debug;
#[cfg(feature = "postgres")]
mod lock;
mod markers;
mod migration;
mod migrator;
mod naming;
mod report;
mod source;
/// SQLite migration execution (`sqlite` feature).
#[cfg(feature = "sqlite")]
pub mod sqlite;

pub use error::{Error, Result, sanitized_detail};
pub use migration::{
    Direction, Migration, ParsedFileName, checksum, has_executable_sql, has_no_transaction_marker,
    irreversible_reason, parse_file_name, parse_irreversible_marker, validate_name,
    validate_version,
};
pub use migrator::Migrator;
pub use report::{
    AppliedMigration, MigratorOptions, RepairOutcome, RevertReport, RunReport, Status,
    ValidationIssue, ValidationReport,
};
pub use source::{
    EmbeddedMigration, current_version, load_embedded, load_filesystem, new_migration_paths,
    version_from_unix_seconds,
};

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Embeds paired migration files from a directory at compile time,
/// returning `&[EmbeddedMigration]` for [`Migrator::embedded`].
///
/// The path is relative to your crate's manifest directory. Pairing
/// is validated at compile time; contents embed via `include_str!`.
/// Adding a brand-new file may require touching a Rust source file
/// for Cargo to re-run the macro.
///
/// ```ignore
/// let migrator = relora_migrate::Migrator::embedded(
///     relora_migrate::migrations!("./migrations"),
/// )?;
/// ```
#[macro_export]
macro_rules! migrations {
    ($dir:literal) => {
        $crate::macros::migrations!($dir, ::relora_migrate)
    };
}

/// Proc-macro re-exports used by [`migrations!`].
#[doc(hidden)]
pub mod macros {
    pub use relora_macros::migrations;
}

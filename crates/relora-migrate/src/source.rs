//! Migration sources: filesystem directory and embedded migrations.
//!
//! Filesystem is the development default. Embedded migrations are
//! compiled into the binary with `include_str!`, so deploys are
//! self-contained:
//!
//! ```ignore
//! use relora_migrate::{EmbeddedMigration, Migrator};
//!
//! let migrator = Migrator::embedded(&[EmbeddedMigration {
//!     version: 20261220220000,
//!     name: "create_users",
//!     up_sql: include_str!("../migrations/20261220220000_create_users.up.sql"),
//!     down_sql: include_str!("../migrations/20261220220000_create_users.down.sql"),
//! }])?;
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::error::{Error, Result};
use crate::migration::{Direction, Migration, parse_file_name, sort_and_check_duplicates};

/// Loads paired migration files from a directory.
///
/// Non-SQL files are ignored. Every `.up.sql` must have a `.down.sql`
/// with the same version and name, and vice versa.
///
/// # Errors
///
/// Returns [`Error::ReadDir`] / [`Error::ReadFile`] on IO failure,
/// [`Error::InvalidFileName`] for malformed `.sql` names,
/// [`Error::MissingDown`] / [`Error::MissingUp`] for unpaired files,
/// and [`Error::DuplicateVersion`] for repeated versions.
pub fn load_filesystem(dir: &Path) -> Result<Vec<Migration>> {
    let entries = std::fs::read_dir(dir).map_err(|source| Error::ReadDir {
        path: dir.to_path_buf(),
        source,
    })?;
    // version -> (name, up, down)
    let mut by_version: BTreeMap<i64, (String, Option<String>, Option<String>)> = BTreeMap::new();
    for entry in entries {
        let entry = entry.map_err(|source| Error::ReadDir {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !std::path::Path::new(file_name)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("sql"))
        {
            continue;
        }
        let parsed = parse_file_name(file_name)?;
        let sql = std::fs::read_to_string(&path).map_err(|source| Error::ReadFile {
            path: path.clone(),
            source,
        })?;
        let slot = by_version
            .entry(parsed.version)
            .or_insert_with(|| (parsed.name.clone(), None, None));
        if slot.0 != parsed.name {
            return Err(Error::DuplicateVersion {
                version: parsed.version,
            });
        }
        match parsed.direction {
            Direction::Up => slot.1 = Some(sql),
            Direction::Down => slot.2 = Some(sql),
        }
    }
    let mut migrations = Vec::with_capacity(by_version.len());
    for (version, (name, up, down)) in by_version {
        let up_sql = up.ok_or(Error::MissingUp {
            version,
            name: name.clone(),
        })?;
        let down_sql = down.ok_or(Error::MissingDown {
            version,
            name: name.clone(),
        })?;
        migrations.push(Migration::new(version, name, up_sql, down_sql)?);
    }
    sort_and_check_duplicates(&mut migrations)?;
    Ok(migrations)
}

/// One embedded migration, typically built with `include_str!`.
#[derive(Debug, Clone, Copy)]
pub struct EmbeddedMigration {
    /// Timestamp version.
    pub version: i64,
    /// Slug name.
    pub name: &'static str,
    /// Forward SQL.
    pub up_sql: &'static str,
    /// Reverse SQL or irreversible marker.
    pub down_sql: &'static str,
}

/// Converts embedded migrations into validated, sorted migrations.
///
/// # Errors
///
/// Returns [`Error::InvalidName`] or [`Error::DuplicateVersion`].
pub fn load_embedded(embedded: &[EmbeddedMigration]) -> Result<Vec<Migration>> {
    let mut migrations = embedded
        .iter()
        .map(|e| Migration::new(e.version, e.name, e.up_sql, e.down_sql))
        .collect::<Result<Vec<_>>>()?;
    sort_and_check_duplicates(&mut migrations)?;
    Ok(migrations)
}

/// Paths for a new migration pair inside `dir`.
#[must_use]
pub fn new_migration_paths(dir: &Path, version: i64, name: &str) -> (PathBuf, PathBuf) {
    (
        dir.join(format!("{version}_{name}.up.sql")),
        dir.join(format!("{version}_{name}.down.sql")),
    )
}

/// Formats a Unix timestamp (seconds) as a UTC `YYYYMMDDHHMMSS` version.
///
/// Uses the civil-from-days algorithm; no date library needed.
#[must_use]
pub fn version_from_unix_seconds(secs: u64) -> i64 {
    let days = i64::try_from(secs / 86_400).unwrap_or(i64::MAX);
    let day_secs = secs % 86_400;
    let (hour, minute, second) = (day_secs / 3600, (day_secs % 3600) / 60, day_secs % 60);
    // Howard Hinnant's civil_from_days, epoch shifted to 0000-03-01.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // [0, 399]
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if month <= 2 { year + 1 } else { year };
    year * 10_000_000_000
        + month * 100_000_000
        + day * 1_000_000
        + i64::try_from(hour).unwrap_or(0) * 10_000
        + i64::try_from(minute).unwrap_or(0) * 100
        + i64::try_from(second).unwrap_or(0)
}

/// Current UTC timestamp version for a new migration.
#[must_use]
pub fn current_version() -> i64 {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    version_from_unix_seconds(secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_formatting_known_timestamps() {
        assert_eq!(version_from_unix_seconds(0), 19_700_101_000_000);
        // 2026-12-20T22:00:00Z
        assert_eq!(version_from_unix_seconds(1_797_804_000), 20_261_220_220_000);
        // Leap day 2024-02-29T12:34:56Z
        assert_eq!(version_from_unix_seconds(1_709_210_096), 20_240_229_123_456);
    }

    #[test]
    fn embedded_loading_sorts_and_validates() {
        let migrations = load_embedded(&[
            EmbeddedMigration {
                version: 20_261_220_220_100,
                name: "b",
                up_sql: "SELECT 1;",
                down_sql: "SELECT 1;",
            },
            EmbeddedMigration {
                version: 20_261_220_220_000,
                name: "a",
                up_sql: "SELECT 1;",
                down_sql: "SELECT 1;",
            },
        ])
        .unwrap();
        assert_eq!(migrations[0].version, 20_261_220_220_000);
        assert!(
            load_embedded(&[EmbeddedMigration {
                version: 20_261_220_220_000,
                name: "Bad Name",
                up_sql: "SELECT 1;",
                down_sql: "SELECT 1;",
            }])
            .is_err()
        );
    }

    #[test]
    fn filesystem_loading_pairs_files() {
        let dir = std::env::temp_dir().join(format!("relora-migrate-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("20261220220000_create_users.up.sql"), "CREATE;").unwrap();
        // Missing down must error.
        assert!(matches!(
            load_filesystem(&dir),
            Err(Error::MissingDown { .. })
        ));
        std::fs::write(dir.join("20261220220000_create_users.down.sql"), "DROP;").unwrap();
        std::fs::write(dir.join("README.md"), "ignored").unwrap();
        let migrations = load_filesystem(&dir).unwrap();
        assert_eq!(migrations.len(), 1);
        assert_eq!(migrations[0].name, "create_users");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

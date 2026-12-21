//! A single versioned migration: paired up/down SQL, markers, checksum.
//!
//! File naming is `<version>_<name>.up.sql` and
//! `<version>_<name>.down.sql`, where `version` is a UTC timestamp
//! (`YYYYMMDDHHMMSS`) and `name` is a lowercase slug. The down file may
//! instead contain a single `-- relora:irreversible <reason>` marker.
//! Either file may carry a `-- relora:no-transaction` marker to opt out
//! of transactional execution (for example `CREATE INDEX CONCURRENTLY`).

use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
pub use crate::markers::{
    has_executable_sql, has_no_transaction_marker, irreversible_reason, parse_irreversible_marker,
};
pub use crate::naming::{
    Direction, ParsedFileName, parse_file_name, validate_name, validate_version,
};

/// SHA-256 checksum (lowercase hex) over up SQL, a NUL separator, and
/// down SQL. Editing either file changes the checksum.
#[must_use]
pub fn checksum(up_sql: &str, down_sql: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(up_sql.as_bytes());
    hasher.update([0u8]);
    hasher.update(down_sql.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        // Writing to a String cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// One migration: version, name, and paired SQL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// Timestamp version (`YYYYMMDDHHMMSS`, UTC).
    pub version: i64,
    /// Slug name, e.g. `create_users`.
    pub name: String,
    /// Forward SQL.
    pub up_sql: String,
    /// Reverse SQL, or SQL containing the irreversible marker.
    pub down_sql: String,
}

impl Migration {
    /// Creates a migration from its parts, validating version, name,
    /// and the irreversible marker.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidVersion`], [`Error::InvalidName`], or
    /// [`Error::InvalidIrreversibleMarker`].
    pub fn new(
        version: i64,
        name: impl Into<String>,
        up_sql: impl Into<String>,
        down_sql: impl Into<String>,
    ) -> Result<Self> {
        let migration = Self {
            version,
            name: name.into(),
            up_sql: up_sql.into(),
            down_sql: down_sql.into(),
        };
        migration.validate()?;
        Ok(migration)
    }

    /// Validates version, name, and irreversible marker. Called by
    /// [`Migration::new`] and again by the migrator, since fields are
    /// public and a struct literal could bypass construction checks.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidVersion`], [`Error::InvalidName`], or
    /// [`Error::InvalidIrreversibleMarker`] with this migration's
    /// version and name filled in.
    pub fn validate(&self) -> Result<()> {
        validate_version(self.version)?;
        validate_name(&self.name)?;
        let reason = parse_irreversible_marker(&self.down_sql).map_err(|_| {
            Error::InvalidIrreversibleMarker {
                version: self.version,
                name: self.name.clone(),
            }
        })?;
        // An empty/comment-only up would apply as a silent no-op
        // while recording success (audit A3-H1). Reject at
        // load/validate time; this includes the untouched
        // `migrate new` template. No no-op marker: a migration
        // that changes nothing should not exist.
        if !has_executable_sql(&self.up_sql) {
            return Err(Error::EmptyUp {
                version: self.version,
                name: self.name.clone(),
            });
        }
        // An empty/comment-only down with no exact marker would
        // revert as a silent no-op while deleting the tracking
        // record (audit A2-H2). Reject at load/validate time; this
        // includes the untouched `migrate new` template.
        if reason.is_none() && !has_executable_sql(&self.down_sql) {
            return Err(Error::EmptyDown {
                version: self.version,
                name: self.name.clone(),
            });
        }
        Ok(())
    }

    /// Checksum of the paired SQL; see [`checksum`].
    #[must_use]
    pub fn checksum(&self) -> String {
        checksum(&self.up_sql, &self.down_sql)
    }

    /// Irreversible reason if the down SQL is marked irreversible.
    #[must_use]
    pub fn irreversible_reason(&self) -> Option<String> {
        irreversible_reason(&self.down_sql)
    }

    /// Whether the up SQL opts out of transactional execution.
    #[must_use]
    pub fn up_no_transaction(&self) -> bool {
        has_no_transaction_marker(&self.up_sql)
    }

    /// Whether the down SQL opts out of transactional execution.
    #[must_use]
    pub fn down_no_transaction(&self) -> bool {
        has_no_transaction_marker(&self.down_sql)
    }

    /// Display identifier `version_name`.
    #[must_use]
    pub fn id(&self) -> String {
        format!("{}_{}", self.version, self.name)
    }
}

/// Sorts migrations by version and rejects duplicates.
///
/// # Errors
///
/// Returns [`Error::DuplicateVersion`] if two migrations share a version.
pub fn sort_and_check_duplicates(migrations: &mut [Migration]) -> Result<()> {
    migrations.sort_by_key(|m| m.version);
    for pair in migrations.windows(2) {
        if pair[0].version == pair[1].version {
            return Err(Error::DuplicateVersion {
                version: pair[0].version,
            });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_up_and_down_file_names() {
        let up = parse_file_name("20261220220000_create_users.up.sql").unwrap();
        assert_eq!(up.version, 20_261_220_220_000);
        assert_eq!(up.name, "create_users");
        assert_eq!(up.direction, Direction::Up);
        let down = parse_file_name("20261220220000_create_users.down.sql").unwrap();
        assert_eq!(down.direction, Direction::Down);
    }

    #[test]
    fn rejects_bad_file_names() {
        for bad in [
            "create_users.up.sql",
            "2026_create_users.up.sql",
            "20261220220000_create_users.sql",
            "20261220220000_create_users.up.txt",
            "2026122022000a_create_users.up.sql",
            "20261220220000.up.sql",
        ] {
            assert!(parse_file_name(bad).is_err(), "expected error for {bad}");
        }
    }

    #[test]
    fn validates_names() {
        assert!(validate_name("create_users2").is_ok());
        for bad in ["", "CreateUsers", "create-users", "2users", "create users"] {
            assert!(validate_name(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn checksum_changes_when_either_side_changes() {
        let base = checksum("CREATE TABLE a;", "DROP TABLE a;");
        assert_eq!(base.len(), 64);
        assert_eq!(base, checksum("CREATE TABLE a;", "DROP TABLE a;"));
        assert_ne!(base, checksum("CREATE TABLE b;", "DROP TABLE a;"));
        assert_ne!(base, checksum("CREATE TABLE a;", "DROP TABLE b;"));
        // Separator prevents boundary ambiguity.
        assert_ne!(checksum("ab", "c"), checksum("a", "bc"));
    }

    #[test]
    fn parses_markers() {
        assert_eq!(
            irreversible_reason("-- relora:irreversible drops user data\n"),
            Some("drops user data".to_owned())
        );
        assert_eq!(
            irreversible_reason("-- relora:irreversible\n"),
            Some("no reason given".to_owned())
        );
        assert_eq!(irreversible_reason("DROP TABLE a;"), None);
        assert!(has_no_transaction_marker(
            "-- relora:no-transaction\nCREATE INDEX CONCURRENTLY i ON t (c);"
        ));
        assert!(!has_no_transaction_marker("CREATE TABLE a;"));
        // Audit6: a BOM before a marker (file saved with
        // one) does not hide it.
        assert_eq!(
            irreversible_reason("\u{feff}-- relora:irreversible drops user data\n"),
            Some("drops user data".to_owned())
        );
        assert!(has_no_transaction_marker(
            "\u{feff}-- relora:no-transaction\nVACUUM;"
        ));
    }

    #[test]
    fn validates_timestamp_versions() {
        assert!(validate_version(20_261_220_220_000).is_ok());
        assert!(validate_version(20_240_229_235_959).is_ok()); // leap day
        for bad in [
            1,
            -20_261_220_220_000,
            20_261_320_220_000, // month 13
            20_261_220_240_000, // hour 24
            20_230_229_120_000, // Feb 29 non-leap
            20_260_231_120_000, // Feb 31
            20_261_220_220_060, // second 60
        ] {
            assert!(validate_version(bad).is_err(), "expected error for {bad}");
        }
        assert!(parse_file_name("20261301220000_bad_month.up.sql").is_err());
        assert!(Migration::new(1, "a", "", "").is_err());
    }

    #[test]
    fn irreversible_marker_is_strict() {
        // Prefix lookalike is not a marker and is invalid.
        assert!(parse_irreversible_marker("-- relora:irreversiblefoo\n").is_err());
        // Marker mixed with executable SQL is invalid, either order.
        assert!(parse_irreversible_marker("-- relora:irreversible x\nDROP TABLE a;").is_err());
        assert!(parse_irreversible_marker("DROP TABLE a;\n-- relora:irreversible x").is_err());
        // Marker with only comments/blank lines is valid.
        assert_eq!(
            parse_irreversible_marker("-- note\n\n-- relora:irreversible drops data\n").unwrap(),
            Some("drops data".to_owned())
        );
        // Plain SQL and comment-only files are not irreversible.
        assert_eq!(parse_irreversible_marker("DROP TABLE a;").unwrap(), None);
        assert_eq!(
            parse_irreversible_marker("-- just a comment\n").unwrap(),
            None
        );
        // Template wording must not trigger the parser (H1 regression).
        assert_eq!(
            parse_irreversible_marker(
                "-- Write reverse SQL here, or replace this file with a single\n\
                 -- marker line: relora : irreversible <reason> (no spaces)\n"
            )
            .unwrap(),
            None
        );
    }

    /// A2-H2 regression: empty/comment-only/near-miss down must be
    /// rejected, never revert as a silent no-op.
    #[test]
    fn empty_or_near_miss_down_rejected() {
        let v = 20_261_220_220_000;
        for down in [
            "",
            "   \n\n",
            "-- just a comment\n",
            "/* block\n comment */\n",
            "-- Revert: x\n-- Write reverse SQL here\n",
        ] {
            assert!(
                matches!(
                    Migration::new(v, "a", "SELECT 1;", down),
                    Err(Error::EmptyDown { .. })
                ),
                "expected EmptyDown for {down:?}"
            );
        }
        for down in [
            "--relora:irreversible drops data\n",
            "--\trelora:irreversible drops data\n",
            "--- relora:irreversible drops data\n",
            "--  relora:irreversible drops data\n",
        ] {
            assert!(
                matches!(
                    Migration::new(v, "a", "SELECT 1;", down),
                    Err(Error::InvalidIrreversibleMarker { .. })
                ),
                "expected InvalidIrreversibleMarker for {down:?}"
            );
        }
        // Exact marker and real SQL are accepted.
        assert!(Migration::new(v, "a", "SELECT 1;", "-- relora:irreversible drops data").is_ok());
        assert!(Migration::new(v, "a", "SELECT 1;", "-- note\nDROP TABLE a;").is_ok());
        // Audit3 low: block comments do not nest (SQLite
        // semantics, matching the transaction-control
        // scanner), so text after the first `*/` is
        // executable.
        assert!(has_executable_sql("-- c\n/* x /* y */ z */\n"));
        assert!(has_executable_sql("/* /* */ SELECT 1; -- */"));
        assert!(!has_executable_sql("/* x /* y */ -- z\n;"));
        assert!(has_executable_sql("/* c */ SELECT 1;"));
    }

    /// A3-H1 regression: empty/comment/semicolon-only up must be
    /// rejected, never apply as a silent no-op. Semicolon-only
    /// down is likewise empty (A3 low).
    #[test]
    fn empty_up_and_semicolon_only_rejected() {
        let v = 20_261_220_220_000;
        for up in [
            "",
            "   \n\n",
            // Audit6: BOM-only / BOM-plus-comment is empty,
            // not a silent no-op apply.
            "\u{feff}",
            "\u{feff}-- just a comment\n",
            "-- just a comment\n",
            "/* block\n comment */\n",
            ";",
            " ; ; \n-- c\n;",
            "-- Migration: a\n-- Write forward SQL here.\n",
        ] {
            assert!(
                matches!(
                    Migration::new(v, "a", up, "DROP TABLE a;"),
                    Err(Error::EmptyUp { .. })
                ),
                "expected EmptyUp for {up:?}"
            );
        }
        for down in [";", " ; ;\n-- c\n;"] {
            assert!(
                matches!(
                    Migration::new(v, "a", "CREATE TABLE a (id int);", down),
                    Err(Error::EmptyDown { .. })
                ),
                "expected EmptyDown for {down:?}"
            );
        }
        assert!(!has_executable_sql("; -- c\n;"));
        assert!(has_executable_sql("; SELECT 1;"));
        // Both directions filled is accepted.
        assert!(Migration::new(v, "a", "CREATE TABLE a (id int);", "DROP TABLE a;").is_ok());
    }

    #[test]
    fn duplicate_versions_rejected_after_sort() {
        let mut migrations = vec![
            Migration::new(20_261_220_220_100, "b", "SELECT 1;", "SELECT 1;").unwrap(),
            Migration::new(20_261_220_220_000, "a", "SELECT 1;", "SELECT 1;").unwrap(),
            Migration::new(20_261_220_220_100, "c", "SELECT 1;", "SELECT 1;").unwrap(),
        ];
        assert!(matches!(
            sort_and_check_duplicates(&mut migrations),
            Err(Error::DuplicateVersion {
                version: 20_261_220_220_100
            })
        ));
    }
}

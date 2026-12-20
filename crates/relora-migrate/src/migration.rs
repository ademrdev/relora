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

/// Direction of a migration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Forward migration (`.up.sql`).
    Up,
    /// Reverse migration (`.down.sql`).
    Down,
}

/// Parsed components of a migration file name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFileName {
    /// Timestamp version.
    pub version: i64,
    /// Migration slug name.
    pub name: String,
    /// File direction.
    pub direction: Direction,
}

/// Parses a migration file name.
///
/// # Errors
///
/// Returns [`Error::InvalidFileName`] if the name does not match
/// `<14-digit version>_<slug>.up.sql` or `.down.sql`, and
/// [`Error::InvalidName`] if the slug is invalid.
pub fn parse_file_name(file_name: &str) -> Result<ParsedFileName> {
    let invalid = || Error::InvalidFileName {
        file_name: file_name.to_owned(),
    };
    let (stem, direction) = if let Some(stem) = file_name.strip_suffix(".up.sql") {
        (stem, Direction::Up)
    } else if let Some(stem) = file_name.strip_suffix(".down.sql") {
        (stem, Direction::Down)
    } else {
        return Err(invalid());
    };
    let (version_str, name) = stem.split_once('_').ok_or_else(invalid)?;
    if version_str.len() != 14 || !version_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let version: i64 = version_str.parse().map_err(|_| invalid())?;
    validate_version(version).map_err(|_| invalid())?;
    validate_name(name)?;
    Ok(ParsedFileName {
        version,
        name: name.to_owned(),
        direction,
    })
}

/// Validates a migration slug: lowercase letters, digits, underscores,
/// starting with a letter.
///
/// # Errors
///
/// Returns [`Error::InvalidName`] for anything else.
pub fn validate_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 100
        && name.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidName {
            name: name.to_owned(),
        })
    }
}

/// Validates a timestamp version: exactly `YYYYMMDDHHMMSS` with a real
/// calendar date (leap years honored) and time of day.
///
/// # Errors
///
/// Returns [`Error::InvalidVersion`] for anything else, including
/// 14-digit values with impossible fields such as month 99.
pub fn validate_version(version: i64) -> Result<()> {
    let invalid = || Error::InvalidVersion { version };
    if !(10_000_000_000_000..=99_999_999_999_999).contains(&version) {
        return Err(invalid());
    }
    let second = version % 100;
    let minute = (version / 100) % 100;
    let hour = (version / 10_000) % 100;
    let day = (version / 1_000_000) % 100;
    let month = (version / 100_000_000) % 100;
    let year = version / 10_000_000_000;
    if hour > 23 || minute > 59 || second > 59 || !(1..=12).contains(&month) {
        return Err(invalid());
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return Err(invalid()),
    };
    if day < 1 || day > days_in_month {
        return Err(invalid());
    }
    Ok(())
}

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
/// Returns [`Error::InvalidIrreversibleMarker`] when a marker-like line
/// is malformed or combined with executable SQL. Version/name in the
/// error are filled by the caller via [`Migration::validate`]; here
/// they are zero/empty placeholders replaced before surfacing.
pub fn parse_irreversible_marker(down_sql: &str) -> Result<Option<String>> {
    let mut reason: Option<String> = None;
    for line in down_sql.lines() {
        let trimmed = line.trim();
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

/// Whether SQL text contains anything executable: non-whitespace
/// outside line (`--`) and block (`/* */`, nestable) comments.
///
/// This is a lexical approximation: comment markers inside string
/// literals or dollar-quoted bodies can confuse it, which can only
/// make validation stricter or looser for exotic down files, never
/// execute anything.
#[must_use]
pub fn has_executable_sql(sql: &str) -> bool {
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut block_depth = 0usize;
    while i < bytes.len() {
        if block_depth > 0 {
            if bytes[i..].starts_with(b"/*") {
                block_depth += 1;
                i += 2;
            } else if bytes[i..].starts_with(b"*/") {
                block_depth -= 1;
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
            block_depth = 1;
            i += 2;
        } else if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else {
            return true;
        }
    }
    false
}

fn marker_error() -> Error {
    Error::InvalidIrreversibleMarker {
        version: 0,
        name: String::new(),
    }
}

/// Whether the SQL carries the `-- relora:no-transaction` marker.
#[must_use]
pub fn has_no_transaction_marker(sql: &str) -> bool {
    sql.lines()
        .any(|line| line.trim() == "-- relora:no-transaction")
}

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
        assert!(!has_executable_sql("-- c\n/* x /* y */ z */\n"));
        assert!(has_executable_sql("/* c */ SELECT 1;"));
    }

    #[test]
    fn duplicate_versions_rejected_after_sort() {
        let mut migrations = vec![
            Migration::new(20_261_220_220_100, "b", "", "SELECT 1;").unwrap(),
            Migration::new(20_261_220_220_000, "a", "", "SELECT 1;").unwrap(),
            Migration::new(20_261_220_220_100, "c", "", "SELECT 1;").unwrap(),
        ];
        assert!(matches!(
            sort_and_check_duplicates(&mut migrations),
            Err(Error::DuplicateVersion {
                version: 20_261_220_220_100
            })
        ));
    }
}

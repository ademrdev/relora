//! Migration file naming: `<version>_<name>.up.sql` parsing and
//! slug/timestamp validation.
//!
//! Split from `migration` for the file-size standard (audit
//! A3-M1); public items are re-exported from `migration` unchanged.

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

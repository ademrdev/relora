//! jiff <-> Postgres conversion layer for `TIMESTAMPTZ`, `DATE`,
//! and `TIME`.
//!
//! The pinned sqlx (0.9) has no jiff support, so Relora implements
//! the three sqlx traits (`Type`, `Encode`, `Decode`, plus
//! `PgHasArrayType` for arrays) on thin wrapper types here
//! instead of depending on another date/time crate. The wire
//! formats are Postgres's binary ones:
//!
//! - `TIMESTAMPTZ`: `i64` microseconds since 2000-01-01 00:00 UTC.
//! - `DATE`: `i32` days since 2000-01-01.
//! - `TIME`: `i64` microseconds since midnight.
//!
//! Semantics, matching what Postgres can store:
//!
//! - Postgres precision is microseconds. Sub-microsecond
//!   nanoseconds in a [`Timestamp`] or [`Time`] are truncated
//!   toward negative infinity (floored) on encode, never rounded
//!   up into the next microsecond.
//! - `infinity` / `-infinity` (`i64::MIN`/`MAX` timestamps,
//!   `i32::MIN`/`MAX` dates) have no jiff representation and are
//!   decode errors, as are values outside jiff's range (civil
//!   years -9999..=9999; the actual instant bounds are
//!   `Timestamp::MIN` = `-009999-01-02T01:59:59Z` and
//!   `Timestamp::MAX` = `9999-12-30T22:00:00.999999999Z`,
//!   chosen so any UTC offset stays representable — a finite
//!   Postgres timestamp on 9999-12-31 is already out of range)
//!   — never silently clamped or wrapped.
//! - Postgres `TIME` allows `24:00:00`; jiff's civil [`Time`]
//!   does not, so it is a decode error rather than wrapping to
//!   midnight.
//! - Text-format values (sqlx normally requests binary) are
//!   parsed too: offsets like `+07` are normalized to the instant
//!   they denote, and `BC` years map to astronomical years
//!   (1 BC is year 0).
//! - Encode range is pre-validated: jiff's range extends
//!   before Postgres's (4713 BC), so a timestamp/date earlier
//!   than Postgres can store is a clear encode error before
//!   anything is sent, never a server-side range failure with
//!   a driver message. (The upper ends need no check: jiff's
//!   maxima are well inside Postgres's.)
//!
//! Error messages name the type only, never the value.

use std::fmt::Write as _;
use std::mem;

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use sqlx::postgres::types::Oid;
use sqlx::postgres::{PgArgumentBuffer, PgHasArrayType, PgTypeInfo, PgValueFormat, PgValueRef};
use sqlx::{Decode, Encode, Postgres, Type};

/// Microseconds from the Unix epoch to the Postgres epoch
/// (2000-01-01 00:00:00 UTC).
const PG_EPOCH_MICROS: i64 = 946_684_800_000_000;

/// Days from the Unix epoch to the Postgres epoch (2000-01-01).
const PG_EPOCH_DAYS: i32 = 10_957;

/// Microseconds in a day; `TIME` values must stay below this
/// (`24:00:00` itself is rejected, see module docs).
const MICROS_PER_DAY: i64 = 86_400_000_000;

/// Earliest `TIMESTAMPTZ` Postgres stores, in microseconds
/// since the Postgres epoch (Julian day 0; the documented
/// 4713 BC bound). jiff instants before this cannot encode.
const PG_MIN_TIMESTAMP_MICROS: i64 = -211_813_488_000_000_000;

/// Earliest `DATE` Postgres stores, in days since the Postgres
/// epoch (Julian day 0). jiff dates before this cannot encode.
const PG_MIN_DATE_DAYS: i32 = -2_451_545;

/// Boxed decode/encode error naming a type only.
type TemporalError = sqlx::error::BoxDynError;

/// Builds a value-free temporal error.
fn temporal_error(message: &'static str) -> TemporalError {
    message.into()
}

/// A [`Timestamp`] bound/decoded as Postgres `TIMESTAMPTZ`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PgTimestamp(pub Timestamp);

/// A civil [`Date`] bound/decoded as Postgres `DATE`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PgDate(pub Date);

/// A civil [`Time`] bound/decoded as Postgres `TIME`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PgTime(pub Time);

impl From<Timestamp> for PgTimestamp {
    fn from(value: Timestamp) -> Self {
        Self(value)
    }
}

impl From<PgTimestamp> for Timestamp {
    fn from(value: PgTimestamp) -> Self {
        value.0
    }
}

impl From<Date> for PgDate {
    fn from(value: Date) -> Self {
        Self(value)
    }
}

impl From<PgDate> for Date {
    fn from(value: PgDate) -> Self {
        value.0
    }
}

impl From<Time> for PgTime {
    fn from(value: Time) -> Self {
        Self(value)
    }
}

impl From<PgTime> for Time {
    fn from(value: PgTime) -> Self {
        value.0
    }
}

/// Implements `Type` + `PgHasArrayType` for a wrapper from its
/// Postgres type OIDs (`pg_type.dat`: `timestamptz` 1184/1185,
/// `date` 1082/1182, `time` 1083/1183). Compatibility is by OID
/// because `PgTypeInfo::with_oid` values do not compare equal to
/// the built-in type infos sqlx reports for columns.
macro_rules! pg_type {
    ($wrapper:ty, $oid:expr, $array_oid:expr) => {
        impl Type<Postgres> for $wrapper {
            fn type_info() -> PgTypeInfo {
                PgTypeInfo::with_oid(Oid($oid))
            }

            fn compatible(ty: &PgTypeInfo) -> bool {
                ty.oid() == Some(Oid($oid))
            }
        }

        impl PgHasArrayType for $wrapper {
            fn array_type_info() -> PgTypeInfo {
                PgTypeInfo::with_oid(Oid($array_oid))
            }

            fn array_compatible(ty: &PgTypeInfo) -> bool {
                ty.oid() == Some(Oid($array_oid))
            }
        }
    };
}

pg_type!(PgTimestamp, 1184, 1185);
pg_type!(PgDate, 1082, 1182);
pg_type!(PgTime, 1083, 1183);

/// Microseconds since the Postgres epoch for `timestamp`,
/// floored to microsecond precision.
fn timestamp_to_pg_micros(timestamp: Timestamp) -> i64 {
    // jiff's second/subsecond split truncates toward zero, so
    // a negative sub-microsecond remainder needs one extra
    // microsecond subtracted to floor. The product fits `i64`
    // for every jiff timestamp.
    let subsec = i64::from(timestamp.subsec_nanosecond());
    let mut micros = timestamp.as_second() * 1_000_000 + subsec / 1_000;
    if subsec % 1_000 < 0 {
        micros -= 1;
    }
    micros - PG_EPOCH_MICROS
}

/// Inverse of [`timestamp_to_pg_micros`].
///
/// # Errors
///
/// `infinity`/`-infinity` and instants outside jiff's range.
fn pg_micros_to_timestamp(micros: i64) -> Result<Timestamp, TemporalError> {
    if micros == i64::MIN || micros == i64::MAX {
        return Err(temporal_error(
            "Postgres TIMESTAMPTZ infinity has no jiff::Timestamp representation",
        ));
    }
    let unix_micros = micros
        .checked_add(PG_EPOCH_MICROS)
        .ok_or_else(|| temporal_error("Postgres TIMESTAMPTZ out of range for jiff::Timestamp"))?;
    Timestamp::from_microsecond(unix_micros)
        .map_err(|_| temporal_error("Postgres TIMESTAMPTZ out of range for jiff::Timestamp"))
}

/// Parses Postgres text-format `TIMESTAMPTZ`
/// (`2026-12-21 10:00:00.123456+07`, optionally `BC`).
fn parse_pg_timestamp_text(text: &str) -> Result<Timestamp, TemporalError> {
    let text = text.trim();
    if text == "infinity" || text == "-infinity" {
        return Err(temporal_error(
            "Postgres TIMESTAMPTZ infinity has no jiff::Timestamp representation",
        ));
    }
    let normalized = normalize_pg_datetime_text(text).ok_or_else(|| {
        temporal_error("cannot parse Postgres TIMESTAMPTZ text as jiff::Timestamp")
    })?;
    normalized
        .parse::<Timestamp>()
        .map_err(|_| temporal_error("cannot parse Postgres TIMESTAMPTZ text as jiff::Timestamp"))
}

/// Normalizes Postgres datetime text to the ISO 8601 form jiff
/// parses: space separator becomes `T`, a bare `+HH` offset gains
/// `:00`, and a trailing `BC` converts the year to astronomical
/// numbering (1 BC -> year 0, 4713 BC -> year -4712). Returns
/// `None` for shapes this does not recognize.
fn normalize_pg_datetime_text(text: &str) -> Option<String> {
    let (text, bc) = match text.strip_suffix(" BC") {
        Some(stripped) => (stripped, true),
        None => (text, false),
    };
    let (date_part, rest) = text.split_once(' ')?;
    let mut normalized = String::with_capacity(text.len() + 4);
    if bc {
        let (year, month_day) = date_part.split_once('-')?;
        let year: i32 = year.parse().ok()?;
        // Astronomical year numbering: 1 BC is year 0.
        // jiff ISO 8601 years outside 0000..=9999 are signed
        // with six digits (`-004712`).
        if write!(normalized, "{:+07}", 1 - year).is_err() {
            return None;
        }
        normalized.push('-');
        normalized.push_str(month_day);
    } else {
        normalized.push_str(date_part);
    }
    normalized.push('T');
    normalized.push_str(rest);
    // A trailing `+HH`/`-HH` offset needs `:00` for ISO 8601;
    // `+HH:MM` (and seconds offsets) pass through unchanged.
    let bytes = normalized.as_bytes();
    if bytes.len() >= 3 {
        let sign = bytes[bytes.len() - 3];
        if (sign == b'+' || sign == b'-')
            && bytes[bytes.len() - 2].is_ascii_digit()
            && bytes[bytes.len() - 1].is_ascii_digit()
        {
            normalized.push_str(":00");
        }
    }
    Some(normalized)
}

/// Days since the Unix epoch for a civil date (Howard Hinnant's
/// `days_from_civil`, proleptic Gregorian calendar).
fn days_from_civil(year: i32, month: i32, day: i32) -> i32 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_prime = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Inverse of [`days_from_civil`]: `(year, month, day)`.
fn civil_from_days(days: i32) -> (i32, i32, i32) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Days since the Postgres epoch for `date`.
fn date_to_pg_days(date: Date) -> i32 {
    days_from_civil(
        i32::from(date.year()),
        i32::from(date.month()),
        i32::from(date.day()),
    ) - PG_EPOCH_DAYS
}

/// Inverse of [`date_to_pg_days`].
///
/// # Errors
///
/// `infinity`/`-infinity` and dates outside jiff's range.
fn pg_days_to_date(days: i32) -> Result<Date, TemporalError> {
    if days == i32::MIN || days == i32::MAX {
        return Err(temporal_error(
            "Postgres DATE infinity has no jiff::civil::Date representation",
        ));
    }
    let unix_days = days
        .checked_add(PG_EPOCH_DAYS)
        .ok_or_else(|| temporal_error("Postgres DATE out of range for jiff::civil::Date"))?;
    let (year, month, day) = civil_from_days(unix_days);
    let year = i16::try_from(year)
        .map_err(|_| temporal_error("Postgres DATE out of range for jiff::civil::Date"))?;
    let month = i8::try_from(month)
        .map_err(|_| temporal_error("Postgres DATE out of range for jiff::civil::Date"))?;
    let day = i8::try_from(day)
        .map_err(|_| temporal_error("Postgres DATE out of range for jiff::civil::Date"))?;
    Date::new(year, month, day)
        .map_err(|_| temporal_error("Postgres DATE out of range for jiff::civil::Date"))
}

/// Parses Postgres text-format `DATE` (`2026-12-21`, optionally
/// `BC`).
fn parse_pg_date_text(text: &str) -> Result<Date, TemporalError> {
    let text = text.trim();
    if text == "infinity" || text == "-infinity" {
        return Err(temporal_error(
            "Postgres DATE infinity has no jiff::civil::Date representation",
        ));
    }
    if let Some(stripped) = text.strip_suffix(" BC") {
        let (year, month_day) = stripped
            .split_once('-')
            .ok_or_else(|| temporal_error("cannot parse Postgres DATE text"))?;
        let year: i32 = year
            .parse()
            .map_err(|_| temporal_error("cannot parse Postgres DATE text"))?;
        return format!("{:+07}-{month_day}", 1 - year)
            .parse::<Date>()
            .map_err(|_| temporal_error("cannot parse Postgres DATE text"));
    }
    text.parse::<Date>()
        .map_err(|_| temporal_error("cannot parse Postgres DATE text"))
}

/// Microseconds since midnight for `time`, floored to
/// microsecond precision.
fn time_to_pg_micros(time: Time) -> i64 {
    let seconds =
        (i64::from(time.hour()) * 60 + i64::from(time.minute())) * 60 + i64::from(time.second());
    seconds * 1_000_000 + i64::from(time.subsec_nanosecond()) / 1_000
}

/// Inverse of [`time_to_pg_micros`].
///
/// # Errors
///
/// Negative values and `24:00:00` or later.
fn pg_micros_to_time(micros: i64) -> Result<Time, TemporalError> {
    if !(0..MICROS_PER_DAY).contains(&micros) {
        return Err(temporal_error(
            "Postgres TIME out of range for jiff::civil::Time (24:00:00 is not supported)",
        ));
    }
    let hour = i8::try_from(micros / 3_600_000_000)
        .map_err(|_| temporal_error("Postgres TIME out of range for jiff::civil::Time"))?;
    let minute = i8::try_from(micros % 3_600_000_000 / 60_000_000)
        .map_err(|_| temporal_error("Postgres TIME out of range for jiff::civil::Time"))?;
    let second = i8::try_from(micros % 60_000_000 / 1_000_000)
        .map_err(|_| temporal_error("Postgres TIME out of range for jiff::civil::Time"))?;
    let subsec_nanosecond = i32::try_from(micros % 1_000_000 * 1_000)
        .map_err(|_| temporal_error("Postgres TIME out of range for jiff::civil::Time"))?;
    Time::new(hour, minute, second, subsec_nanosecond)
        .map_err(|_| temporal_error("Postgres TIME out of range for jiff::civil::Time"))
}

/// Parses Postgres text-format `TIME` (`23:59:59.999999`).
fn parse_pg_time_text(text: &str) -> Result<Time, TemporalError> {
    let text = text.trim();
    // jiff parses `24:00:00` as midnight in some contexts; the
    // binary path rejects it, so reject it here too instead of
    // silently wrapping.
    if text.starts_with("24:") {
        return Err(temporal_error(
            "Postgres TIME out of range for jiff::civil::Time (24:00:00 is not supported)",
        ));
    }
    text.parse::<Time>()
        .map_err(|_| temporal_error("cannot parse Postgres TIME text"))
}

/// Encode-range error for a timestamp Postgres cannot store,
/// or `None` when it can. Checked before binding so callers
/// get a clear `Error::Encode`, not a server range failure.
pub(crate) fn timestamp_encode_error(timestamp: Timestamp) -> Option<&'static str> {
    (timestamp_to_pg_micros(timestamp) < PG_MIN_TIMESTAMP_MICROS).then_some(
        "jiff::Timestamp out of range for Postgres TIMESTAMPTZ (Postgres range is 4713 BC to 294276 AD)",
    )
}

/// Encode-range error for a date Postgres cannot store; see
/// [`timestamp_encode_error`].
pub(crate) fn date_encode_error(date: Date) -> Option<&'static str> {
    (date_to_pg_days(date) < PG_MIN_DATE_DAYS).then_some(
        "jiff::civil::Date out of range for Postgres DATE (Postgres range is 4713 BC to 5874897 AD)",
    )
}

impl Encode<'_, Postgres> for PgTimestamp {
    fn encode_by_ref(
        &self,
        buf: &mut PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, TemporalError> {
        if let Some(message) = timestamp_encode_error(self.0) {
            return Err(temporal_error(message));
        }
        Encode::<Postgres>::encode(timestamp_to_pg_micros(self.0), buf)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for PgTimestamp {
    fn decode(value: PgValueRef<'r>) -> Result<Self, TemporalError> {
        let timestamp = match value.format() {
            PgValueFormat::Binary => pg_micros_to_timestamp(Decode::<Postgres>::decode(value)?)?,
            PgValueFormat::Text => parse_pg_timestamp_text(value.as_str()?)?,
        };
        Ok(Self(timestamp))
    }
}

impl Encode<'_, Postgres> for PgDate {
    fn encode_by_ref(
        &self,
        buf: &mut PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, TemporalError> {
        if let Some(message) = date_encode_error(self.0) {
            return Err(temporal_error(message));
        }
        Encode::<Postgres>::encode(date_to_pg_days(self.0), buf)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i32>()
    }
}

impl<'r> Decode<'r, Postgres> for PgDate {
    fn decode(value: PgValueRef<'r>) -> Result<Self, TemporalError> {
        let date = match value.format() {
            PgValueFormat::Binary => pg_days_to_date(Decode::<Postgres>::decode(value)?)?,
            PgValueFormat::Text => parse_pg_date_text(value.as_str()?)?,
        };
        Ok(Self(date))
    }
}

impl Encode<'_, Postgres> for PgTime {
    fn encode_by_ref(
        &self,
        buf: &mut PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, TemporalError> {
        Encode::<Postgres>::encode(time_to_pg_micros(self.0), buf)
    }

    fn size_hint(&self) -> usize {
        mem::size_of::<i64>()
    }
}

impl<'r> Decode<'r, Postgres> for PgTime {
    fn decode(value: PgValueRef<'r>) -> Result<Self, TemporalError> {
        let time = match value.format() {
            PgValueFormat::Binary => pg_micros_to_time(Decode::<Postgres>::decode(value)?)?,
            PgValueFormat::Text => parse_pg_time_text(value.as_str()?)?,
        };
        Ok(Self(time))
    }
}

#[cfg(test)]
mod tests;

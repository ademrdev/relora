//! SQL dialect abstraction: the one place backend SQL differences
//! are named, so generated SQL is parameterized by dialect instead
//! of assuming Postgres everywhere.
//!
//! Audit findings that shaped this module (Phase 5.1): core SQL
//! generation hardcoded Postgres `$n` placeholders, `ILIKE`,
//! `NOW()`, `::DOUBLE PRECISION` / `::TEXT` / `::NUMERIC` casts,
//! `FOR UPDATE`/`SKIP LOCKED`/`NOWAIT`, the `DEFAULT` keyword
//! inside multi-row `VALUES`, `OFFSET` without `LIMIT`, and
//! Postgres NULL ordering. `RETURNING`, `ON CONFLICT ... DO
//! UPDATE SET ... = EXCLUDED.col` (including the soft-delete
//! partial-index predicate), double-quoted identifiers, `FALSE`,
//! and table-qualified assignment RHS are shared with SQLite
//! (>= 3.35 for `RETURNING`) and render identically. Postgres
//! arrays, `TIMESTAMPTZ`/`JSONB`/`UUID` native types, and advisory
//! locks have no SQLite equivalent: arrays are an encode error on
//! SQLite, the temporal/uuid/json types map to documented text
//! storage (see [`Dialect::coerce_decoded`]), and migration
//! locking uses `BEGIN IMMEDIATE` instead of an advisory lock.
//!
//! The executor reports its dialect through
//! [`Executor::dialect`](crate::Executor::dialect); every builder
//! terminal renders for that dialect. The value-free `to_sql`
//! renderers default to Postgres (the historical rendering) and
//! gain `to_sql_for` variants for other dialects.

use crate::error::{Error, Result};
use crate::meta::{ColumnMeta, ColumnType};
use crate::value::Value;

/// A SQL dialect Relora can generate statements for.
///
/// Adding a variant is a breaking change for exhaustive matches;
/// Relora is pre-1.0 and backends are first-party, so the enum is
/// deliberately exhaustive rather than `#[non_exhaustive]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Dialect {
    /// Postgres: `$n` placeholders, native types, row locking.
    #[default]
    Postgres,
    /// SQLite: `?` placeholders, storage-class types, no row
    /// locking (see the `relora-sqlite` crate docs).
    Sqlite,
}

impl Dialect {
    /// Short dialect name (`"postgres"` / `"sqlite"`), for errors
    /// and logs. Never contains user data.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Sqlite => "sqlite",
        }
    }

    /// Renders the placeholder for the parameter at 1-based
    /// position `index`: `$n` on Postgres, `?` on SQLite (SQLite
    /// binds positionally, so the index is not spelled out).
    #[must_use]
    pub fn placeholder(self, index: usize) -> String {
        let mut out = String::new();
        self.write_placeholder(&mut out, index);
        out
    }

    /// Appends the placeholder for 1-based position `index` to
    /// `out`; see [`Dialect::placeholder`].
    pub fn write_placeholder(self, out: &mut String, index: usize) {
        match self {
            Self::Postgres => {
                // Hand-rolled digits: placeholders render once
                // per bound parameter (a 100-key `IN` list
                // renders 100), so this avoids `fmt` machinery
                // on a hot rendering path.
                out.push('$');
                let mut digits = [0_u8; 20];
                let mut pos = digits.len();
                let mut rest = index;
                loop {
                    pos -= 1;
                    digits[pos] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
                    rest /= 10;
                    if rest == 0 {
                        break;
                    }
                }
                // Digits are ASCII by construction.
                if let Ok(text) = std::str::from_utf8(&digits[pos..]) {
                    out.push_str(text);
                }
            }
            Self::Sqlite => out.push('?'),
        }
    }

    /// Bound-parameter budget for one statement. Postgres allows
    /// 65,535; SQLite's `SQLITE_MAX_VARIABLE_NUMBER` is 32,766 in
    /// modern builds (999 in ancient ones), so the SQLite budget
    /// stays safely under the modern limit. Larger `IN` lists and
    /// bulk inserts chunk or error instead of failing in the
    /// driver.
    pub(crate) const fn max_params(self) -> usize {
        match self {
            Self::Postgres => 60_000,
            Self::Sqlite => 30_000,
        }
    }

    /// Whether the dialect supports `FOR UPDATE` / `FOR SHARE` /
    /// `SKIP LOCKED` / `NOWAIT` row locking. SQLite has only
    /// database-level write locking, so user-requested row locking
    /// is an explicit error there rather than a silent no-op.
    #[must_use]
    pub const fn supports_row_locking(self) -> bool {
        matches!(self, Self::Postgres)
    }

    /// Converts a raw decoded value into the shape a model column
    /// of type `column.ty` expects, for backends whose storage
    /// classes are coarser than Relora's value types.
    ///
    /// Postgres decodes natively typed values, so this is the
    /// identity there. SQLite stores Relora types as: `bool` /
    /// integers as `INTEGER`, floats as `REAL`, `String` / text
    /// enums / `Uuid` / timestamps / dates / times / JSON as
    /// `TEXT` (timestamps are fixed-width RFC 3339 UTC text, so
    /// lexicographic order is chronological order), and bytes as
    /// `BLOB`. A 16-byte `BLOB` is also accepted for `Uuid`
    /// columns. Anything else is a decode error naming the column
    /// and expected type, never the value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when the stored value cannot be
    /// the column's type (wrong storage class, out-of-range
    /// integer, unparseable timestamp/uuid/json text, or an array
    /// column, which SQLite does not support).
    pub fn coerce_decoded(self, column: &ColumnMeta, value: Value) -> Result<Value> {
        self.coerce_for_type(column.ty, column.name, value)
    }

    /// [`Dialect::coerce_decoded`] keyed by an explicit type and
    /// column label (aggregate/group/join decoding, where the
    /// expected type comes from model metadata but the value did
    /// not come through a model fetch).
    ///
    /// # Errors
    ///
    /// See [`Dialect::coerce_decoded`].
    pub fn coerce_for_type(self, ty: ColumnType, column: &str, value: Value) -> Result<Value> {
        if matches!(self, Self::Postgres) || value.is_null() {
            return Ok(value);
        }
        let mismatch = |expected: &str, value: &Value| {
            Error::decode(
                column,
                format!(
                    "expected {expected} (sqlite storage), found {}",
                    value.type_name()
                ),
            )
        };
        let coerced =
            match (ty, value) {
                (ColumnType::Unknown, value) => value,
                (ColumnType::Bool, Value::Bool(v)) => Value::Bool(v),
                (ColumnType::Bool, Value::I64(0)) => Value::Bool(false),
                (ColumnType::Bool, Value::I64(1)) => Value::Bool(true),
                (ColumnType::I16, Value::I16(v)) => Value::I16(v),
                (ColumnType::I16, Value::I64(v)) => i16::try_from(v)
                    .map(Value::I16)
                    .map_err(|_| mismatch("i16 in range", &Value::I64(v)))?,
                (ColumnType::I32, Value::I32(v)) => Value::I32(v),
                (ColumnType::I32, Value::I64(v)) => i32::try_from(v)
                    .map(Value::I32)
                    .map_err(|_| mismatch("i32 in range", &Value::I64(v)))?,
                (ColumnType::I64, Value::I64(v)) => Value::I64(v),
                (ColumnType::I64, Value::I32(v)) => Value::I64(i64::from(v)),
                (ColumnType::I64, Value::I16(v)) => Value::I64(i64::from(v)),
                (ColumnType::F32, Value::F32(v)) => Value::F32(v),
                (ColumnType::F32, Value::F64(v)) => {
                    // Narrowing is the point (REAL storage is f64);
                    // overflow to infinity is rejected just below.
                    #[allow(clippy::cast_possible_truncation)]
                    let narrowed = v as f32;
                    if v.is_finite() && narrowed.is_infinite() {
                        return Err(mismatch("f32 in range", &Value::F64(v)));
                    }
                    Value::F32(narrowed)
                }
                (ColumnType::F32, Value::I64(v)) => {
                    // Integer stored in a REAL column: convert as
                    // SQLite affinity would, precision loss included.
                    #[allow(clippy::cast_precision_loss)]
                    Value::F32(v as f32)
                }
                (ColumnType::F64, Value::F64(v)) => Value::F64(v),
                (ColumnType::F64, Value::F32(v)) => Value::F64(f64::from(v)),
                (ColumnType::F64, Value::I64(v)) => {
                    // Integer stored in a REAL column: convert as
                    // SQLite affinity would, precision loss included.
                    #[allow(clippy::cast_precision_loss)]
                    Value::F64(v as f64)
                }
                (ColumnType::Text, Value::Text(v)) => Value::Text(v),
                (ColumnType::Bytes, Value::Bytes(v)) => Value::Bytes(v),
                (ColumnType::Uuid, Value::Uuid(v)) => Value::Uuid(v),
                (ColumnType::Uuid, Value::Text(v)) => v
                    .parse::<uuid::Uuid>()
                    .map(Value::Uuid)
                    .map_err(|_| mismatch("uuid text", &Value::Text(v)))?,
                (ColumnType::Uuid, Value::Bytes(v)) => {
                    let bytes: [u8; 16] = v
                        .as_slice()
                        .try_into()
                        .map_err(|_| mismatch("uuid text or 16-byte blob", &Value::Bytes(v)))?;
                    Value::Uuid(uuid::Uuid::from_bytes(bytes))
                }
                (ColumnType::Timestamp, Value::Timestamp(v)) => Value::Timestamp(v),
                (ColumnType::Timestamp, Value::Text(v)) => parse_timestamp_text(&v)
                    .map(Value::Timestamp)
                    .ok_or_else(|| mismatch("timestamp RFC 3339 text", &Value::Text(v)))?,
                (ColumnType::Date, Value::Date(v)) => Value::Date(v),
                (ColumnType::Date, Value::Text(v)) => v
                    .parse::<jiff::civil::Date>()
                    .map(Value::Date)
                    .map_err(|_| mismatch("date ISO text", &Value::Text(v)))?,
                (ColumnType::Time, Value::Time(v)) => Value::Time(v),
                (ColumnType::Time, Value::Text(v)) => v
                    .parse::<jiff::civil::Time>()
                    .map(Value::Time)
                    .map_err(|_| mismatch("time ISO text", &Value::Text(v)))?,
                (ColumnType::Json, Value::Json(v)) => Value::Json(v),
                (ColumnType::Json, Value::Text(v)) => serde_json::from_str::<serde_json::Value>(&v)
                    .map(Value::Json)
                    .map_err(|_| mismatch("json text", &Value::Text(v)))?,
                (ColumnType::Array(_), value) => {
                    return Err(Error::decode(
                        column,
                        format!(
                            "array columns are not supported on sqlite, found {}",
                            value.type_name()
                        ),
                    ));
                }
                (_, value) => return Err(mismatch(ty_label(ty), &value)),
            };
        Ok(coerced)
    }
}

/// Short label for a column type, for decode errors.
const fn ty_label(ty: ColumnType) -> &'static str {
    match ty {
        ColumnType::Unknown => "value",
        ColumnType::Bool => "bool",
        ColumnType::I16 => "i16",
        ColumnType::I32 => "i32",
        ColumnType::I64 => "i64",
        ColumnType::F32 => "f32",
        ColumnType::F64 => "f64",
        ColumnType::Text => "text",
        ColumnType::Bytes => "bytes",
        ColumnType::Uuid => "uuid",
        ColumnType::Timestamp => "timestamp",
        ColumnType::Date => "date",
        ColumnType::Time => "time",
        ColumnType::Json => "json",
        ColumnType::Array(_) => "array",
    }
}

/// Parses stored timestamp text: RFC 3339 (the form Relora binds,
/// fixed-width UTC) or SQLite's `CURRENT_TIMESTAMP` form
/// (`YYYY-MM-DD HH:MM:SS[.fff]`, always UTC), so schema defaults
/// using either spelling decode. Returns `None` for anything else
/// (including integer epoch storage, which is ambiguous between
/// seconds/milliseconds/microseconds and therefore unsupported).
pub(crate) fn parse_timestamp_text(text: &str) -> Option<jiff::Timestamp> {
    if let Ok(timestamp) = text.parse::<jiff::Timestamp>() {
        return Some(timestamp);
    }
    // CURRENT_TIMESTAMP form: space separator, no offset, UTC.
    let normalized = text.replacen(' ', "T", 1);
    format!("{normalized}Z").parse::<jiff::Timestamp>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::ColumnFlags;

    fn column(ty: ColumnType) -> ColumnMeta {
        ColumnMeta {
            name: "col",
            field: "col",
            flags: ColumnFlags::NONE,
            ty,
        }
    }

    #[test]
    fn placeholders_differ_by_dialect() {
        assert_eq!(Dialect::Postgres.placeholder(3), "$3");
        assert_eq!(Dialect::Postgres.placeholder(1), "$1");
        assert_eq!(Dialect::Postgres.placeholder(60_000), "$60000");
        assert_eq!(Dialect::Sqlite.placeholder(3), "?");
        assert_eq!(Dialect::default(), Dialect::Postgres);
        assert!(Dialect::Postgres.supports_row_locking());
        assert!(!Dialect::Sqlite.supports_row_locking());
    }

    #[test]
    fn postgres_coercion_is_identity() {
        let value = Value::I64(1);
        assert_eq!(
            Dialect::Postgres
                .coerce_decoded(&column(ColumnType::Bool), value.clone())
                .unwrap(),
            value
        );
    }

    #[test]
    fn sqlite_coercion_maps_storage_classes() {
        let sqlite = Dialect::Sqlite;
        assert_eq!(
            sqlite
                .coerce_decoded(&column(ColumnType::Bool), Value::I64(1))
                .unwrap(),
            Value::Bool(true)
        );
        assert!(
            sqlite
                .coerce_decoded(&column(ColumnType::Bool), Value::I64(2))
                .is_err()
        );
        assert_eq!(
            sqlite
                .coerce_decoded(&column(ColumnType::I32), Value::I64(-5))
                .unwrap(),
            Value::I32(-5)
        );
        assert!(
            sqlite
                .coerce_decoded(&column(ColumnType::I16), Value::I64(70_000))
                .is_err()
        );
        assert_eq!(
            sqlite
                .coerce_decoded(&column(ColumnType::F32), Value::F64(1.5))
                .unwrap(),
            Value::F32(1.5)
        );
        let uuid = uuid::Uuid::from_u128(42);
        assert_eq!(
            sqlite
                .coerce_decoded(&column(ColumnType::Uuid), Value::Text(uuid.to_string()))
                .unwrap(),
            Value::Uuid(uuid)
        );
        assert_eq!(
            sqlite
                .coerce_decoded(
                    &column(ColumnType::Uuid),
                    Value::Bytes(uuid.as_bytes().to_vec())
                )
                .unwrap(),
            Value::Uuid(uuid)
        );
        assert_eq!(
            sqlite
                .coerce_decoded(
                    &column(ColumnType::Json),
                    Value::Text("{\"a\":1}".to_owned())
                )
                .unwrap(),
            Value::Json(serde_json::json!({"a": 1}))
        );
        assert!(
            sqlite
                .coerce_decoded(&column(ColumnType::Json), Value::Text("nope".to_owned()))
                .is_err()
        );
        // NULL passes through for every type; arrays are rejected.
        assert_eq!(
            sqlite
                .coerce_decoded(&column(ColumnType::Timestamp), Value::Null)
                .unwrap(),
            Value::Null
        );
        assert!(
            sqlite
                .coerce_decoded(
                    &column(ColumnType::Array(crate::ArrayElementType::I64)),
                    Value::Text("[]".to_owned())
                )
                .is_err()
        );
    }

    #[test]
    fn sqlite_timestamp_text_forms() {
        let sqlite = Dialect::Sqlite;
        let expected = "2026-12-21T01:02:03.123456789Z"
            .parse::<jiff::Timestamp>()
            .unwrap();
        assert_eq!(
            sqlite
                .coerce_decoded(
                    &column(ColumnType::Timestamp),
                    Value::Text("2026-12-21T01:02:03.123456789Z".to_owned())
                )
                .unwrap(),
            Value::Timestamp(expected)
        );
        // CURRENT_TIMESTAMP spelling (space, no offset) is UTC.
        let current = sqlite
            .coerce_decoded(
                &column(ColumnType::Timestamp),
                Value::Text("2026-12-21 01:02:03".to_owned()),
            )
            .unwrap();
        assert_eq!(
            current,
            Value::Timestamp("2026-12-21T01:02:03Z".parse().unwrap())
        );
        // Integer epoch storage is rejected, never guessed.
        assert!(
            sqlite
                .coerce_decoded(&column(ColumnType::Timestamp), Value::I64(1_700_000_000))
                .is_err()
        );
    }
}

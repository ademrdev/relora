//! Decoding Postgres rows into core [`Value`]s.
//!
//! Decoding is driven by the column's Postgres type name as
//! reported by sqlx (`INT8`, `TIMESTAMPTZ`, `TEXT[]`, ...). The
//! type is validated before NULL is considered: a NULL in an
//! unsupported column (naive `TIMESTAMP`, plain `JSON`,
//! `NUMERIC`, ...) is still a decode error, never a silent
//! [`Value::Null`] that would mask a schema mismatch. NULL in a
//! supported column decodes to [`Value::Null`]. Unsupported types
//! (including `NUMERIC`, whose `Decimal` support is deferred)
//! produce [`Error::Decode`] naming the type, never the value.
//! Driver decode failures keep their detail only when it is
//! one of Relora's own static, value-free temporal messages
//! (infinity, out of range, `24:00:00`, unparseable text), so
//! `cannot decode column at: cannot decode TIMESTAMPTZ value:
//! Postgres TIMESTAMPTZ infinity has no jiff::Timestamp
//! representation` stays diagnosable without ever echoing a
//! fetched value.
//! Timestamps must be `TIMESTAMPTZ` and JSON must be `JSONB`:
//! naive `TIMESTAMP` (no zone to interpret it in) and plain
//! `JSON` are decode errors explaining the required type.

use relora_core::{ArrayElementType, Error, RawRow, Result, Value};
use sqlx::postgres::PgRow;
use sqlx::{Column as _, Row as _, TypeInfo as _, ValueRef as _};
use uuid::Uuid;

use crate::temporal::{PgDate, PgTime, PgTimestamp};

/// Decodes one row into a [`RawRow`].
///
/// # Errors
///
/// Returns [`Error::Decode`] for unsupported column types or
/// driver decode failures.
pub(crate) fn decode_row(row: &PgRow) -> Result<RawRow> {
    let mut columns = Vec::with_capacity(row.columns().len());
    for (index, column) in row.columns().iter().enumerate() {
        let value = decode_column(row, index, column.name(), column.type_info().name())?;
        columns.push((column.name().to_owned(), value));
    }
    Ok(RawRow::new(columns))
}

/// Decodes one row into just its values, in column order: the
/// index-decode fast path for model-shaped fetches, where the
/// caller knows the column order from metadata and cloning
/// every column name into a [`RawRow`] would be pure
/// overhead. Column names are only borrowed (for error
/// messages), never allocated. Type validation, NULL
/// handling, and sanitized errors are exactly
/// [`decode_row`]'s — both funnel through `decode_column`.
///
/// # Errors
///
/// Returns [`Error::Decode`] for unsupported column types or
/// driver decode failures.
pub(crate) fn decode_values(row: &PgRow) -> Result<Vec<Value>> {
    let mut values = Vec::with_capacity(row.columns().len());
    for (index, column) in row.columns().iter().enumerate() {
        values.push(decode_column(
            row,
            index,
            column.name(),
            column.type_info().name(),
        )?);
    }
    Ok(values)
}

/// Rejects unsupported column types (with the required-type
/// guidance) before any value — including NULL — is decoded.
fn check_supported_type(name: &str, type_name: &str) -> Result<()> {
    let (element, is_array) = match type_name.strip_suffix("[]") {
        Some(element) => (element, true),
        None => (type_name, false),
    };
    match element {
        // Text family, scalar and array: TEXT/VARCHAR/BPCHAR
        // (char(n); sqlx reports its array element type as CHAR,
        // so CHAR[] is BPCHAR[]), NAME, and the single-byte
        // "char" type (reported quoted, "\"CHAR\"") all decode
        // as text (see decode_column/decode_array).
        "BOOL" | "INT2" | "INT4" | "INT8" | "FLOAT4" | "FLOAT8" | "BYTEA" | "UUID"
        | "TIMESTAMPTZ" | "DATE" | "TIME" | "JSONB" | "TEXT" | "VARCHAR" | "BPCHAR" | "NAME"
        | "CHAR" | "\"CHAR\"" => Ok(()),
        "TIMESTAMP" => Err(Error::decode(
            name,
            if is_array {
                "TIMESTAMP[] without time zone is not supported; use TIMESTAMPTZ[]"
            } else {
                "TIMESTAMP without time zone is not supported; use TIMESTAMPTZ"
            },
        )),
        "JSON" => Err(Error::decode(
            name,
            if is_array {
                "JSON[] is not supported; use JSONB[]"
            } else {
                "JSON is not supported; use JSONB"
            },
        )),
        "NUMERIC" => Err(Error::decode(
            name,
            "NUMERIC/Decimal support is deferred to a later phase",
        )),
        other => Err(Error::decode(
            name,
            if is_array {
                format!("unsupported Postgres array element type {other}")
            } else {
                format!("unsupported Postgres type {other}")
            },
        )),
    }
}

/// Decodes one column by Postgres type name.
fn decode_column(row: &PgRow, index: usize, name: &str, type_name: &str) -> Result<Value> {
    // Type first, NULL second: NULL TIMESTAMP/JSON/NUMERIC must
    // error like a non-NULL value would.
    check_supported_type(name, type_name)?;
    let raw = row
        .try_get_raw(index)
        .map_err(|_| Error::decode(name, format!("cannot read {type_name} column")))?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    if let Some(element) = type_name.strip_suffix("[]") {
        return decode_array(row, index, name, element);
    }
    let value = match type_name {
        "BOOL" => Value::Bool(get(row, index, name, type_name)?),
        "INT2" => Value::I16(get(row, index, name, type_name)?),
        "INT4" => Value::I32(get(row, index, name, type_name)?),
        "INT8" => Value::I64(get(row, index, name, type_name)?),
        "FLOAT4" => Value::F32(get(row, index, name, type_name)?),
        "FLOAT8" => Value::F64(get(row, index, name, type_name)?),
        "TEXT" | "VARCHAR" | "BPCHAR" | "CHAR" | "NAME" => {
            Value::Text(get(row, index, name, type_name)?)
        }
        // Single-byte "char" (sqlx reports the type name quoted,
        // as "\"CHAR\""): sqlx decodes it as i8 (String is not
        // compatible with CHAR); render the byte as text, with 0
        // as the empty string Postgres displays.
        "\"CHAR\"" => Value::Text(char_text(get::<i8>(row, index, name, type_name)?)),
        "BYTEA" => Value::Bytes(get(row, index, name, type_name)?),
        "UUID" => Value::Uuid(get(row, index, name, type_name)?),
        "TIMESTAMPTZ" => Value::Timestamp(get::<PgTimestamp>(row, index, name, type_name)?.into()),
        "TIMESTAMP" => {
            return Err(Error::decode(
                name,
                "TIMESTAMP without time zone is not supported; use TIMESTAMPTZ",
            ));
        }
        "DATE" => Value::Date(get::<PgDate>(row, index, name, type_name)?.into()),
        "TIME" => Value::Time(get::<PgTime>(row, index, name, type_name)?.into()),
        "JSONB" => Value::Json(get::<serde_json::Value>(row, index, name, type_name)?),
        "JSON" => {
            return Err(Error::decode(name, "JSON is not supported; use JSONB"));
        }
        "NUMERIC" => {
            return Err(Error::decode(
                name,
                "NUMERIC/Decimal support is deferred to a later phase",
            ));
        }
        other => {
            return Err(Error::decode(
                name,
                format!("unsupported Postgres type {other}"),
            ));
        }
    };
    Ok(value)
}

/// Decodes an array column; elements may be NULL.
fn decode_array(row: &PgRow, index: usize, name: &str, element: &str) -> Result<Value> {
    macro_rules! array_of {
        ($ty:ty, $variant:ident) => {{
            let items: Vec<Option<$ty>> = get(row, index, name, element)?;
            Value::Array {
                element: ArrayElementType::$variant,
                items: items
                    .into_iter()
                    .map(|item| item.map_or(Value::Null, |item| Value::$variant(item.into())))
                    .collect(),
            }
        }};
    }
    let value = match element {
        "BOOL" => array_of!(bool, Bool),
        "INT2" => array_of!(i16, I16),
        "INT4" => array_of!(i32, I32),
        "INT8" => array_of!(i64, I64),
        "FLOAT4" => array_of!(f32, F32),
        "FLOAT8" => array_of!(f64, F64),
        // CHAR here is the BPCHAR (char(n)) element type name
        // sqlx reports for BPCHAR[].
        "TEXT" | "VARCHAR" | "BPCHAR" | "CHAR" | "NAME" => array_of!(String, Text),
        // "char"[] elements decode as i8 bytes, like the scalar.
        "\"CHAR\"" => {
            let items: Vec<Option<i8>> = get(row, index, name, element)?;
            Value::Array {
                element: ArrayElementType::Text,
                items: items
                    .into_iter()
                    .map(|item| item.map_or(Value::Null, |byte| Value::Text(char_text(byte))))
                    .collect(),
            }
        }
        "BYTEA" => array_of!(Vec<u8>, Bytes),
        "UUID" => array_of!(Uuid, Uuid),
        "TIMESTAMPTZ" => array_of!(PgTimestamp, Timestamp),
        "DATE" => array_of!(PgDate, Date),
        "TIME" => array_of!(PgTime, Time),
        "JSONB" => array_of!(serde_json::Value, Json),
        "JSON" => {
            return Err(Error::decode(name, "JSON[] is not supported; use JSONB[]"));
        }
        "TIMESTAMP" => {
            return Err(Error::decode(
                name,
                "TIMESTAMP[] without time zone is not supported; use TIMESTAMPTZ[]",
            ));
        }
        other => {
            return Err(Error::decode(
                name,
                format!("unsupported Postgres array element type {other}"),
            ));
        }
    };
    Ok(value)
}

/// Renders a single-byte `"char"` value as text: byte 0 is the
/// empty string (as Postgres displays it); other bytes map to
/// the corresponding Latin-1 character.
fn char_text(byte: i8) -> String {
    match byte.cast_unsigned() {
        0 => String::new(),
        byte => char::from(byte).to_string(),
    }
}

/// `try_get` with a sanitized decode error: the detail is
/// preserved only when it is a known static, value-free
/// message (see [`sanitized_detail`]).
fn get<'r, T>(row: &'r PgRow, index: usize, name: &str, type_name: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.try_get::<T, _>(index)
        .map_err(|err| match sanitized_detail(&err) {
            Some(detail) => {
                Error::decode(name, format!("cannot decode {type_name} value: {detail}"))
            }
            None => Error::decode(name, format!("cannot decode {type_name} value")),
        })
}

/// Static, value-free decode messages Relora's temporal layer
/// produces; the only driver detail ever preserved in an
/// [`Error::Decode`]. Exact-match whitelist: any other driver
/// message (which could embed a fetched value) is dropped.
const SANITIZED_DETAILS: &[&str] = &[
    "Postgres TIMESTAMPTZ infinity has no jiff::Timestamp representation",
    "Postgres TIMESTAMPTZ out of range for jiff::Timestamp",
    "cannot parse Postgres TIMESTAMPTZ text as jiff::Timestamp",
    "Postgres DATE infinity has no jiff::civil::Date representation",
    "Postgres DATE out of range for jiff::civil::Date",
    "cannot parse Postgres DATE text",
    "Postgres TIME out of range for jiff::civil::Time (24:00:00 is not supported)",
    "Postgres TIME out of range for jiff::civil::Time",
    "cannot parse Postgres TIME text",
];

/// The whitelisted detail of a driver decode error, if any.
fn sanitized_detail(err: &sqlx::Error) -> Option<&'static str> {
    let (sqlx::Error::ColumnDecode { source, .. } | sqlx::Error::Decode(source)) = err else {
        return None;
    };
    let message = source.to_string();
    SANITIZED_DETAILS
        .iter()
        .copied()
        .find(|known| *known == message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsupported_types_rejected_before_null() {
        // check_supported_type runs before the NULL check, so
        // these errors fire for NULL values too.
        for (type_name, needle) in [
            ("TIMESTAMP", "TIMESTAMPTZ"),
            ("TIMESTAMP[]", "TIMESTAMPTZ[]"),
            ("JSON", "JSONB"),
            ("JSON[]", "JSONB[]"),
            ("NUMERIC", "NUMERIC"),
            ("MONEY", "unsupported"),
            ("MONEY[]", "unsupported"),
        ] {
            let err = check_supported_type("col", type_name).unwrap_err();
            assert!(err.to_string().contains(needle), "{type_name}: {err}");
        }
        assert_eq!(char_text(0), "");
        assert_eq!(char_text(97), "a");
        // Whitelisted temporal detail is preserved; anything
        // else (potentially value-bearing) is dropped.
        let known = sqlx::Error::ColumnDecode {
            index: "0".to_owned(),
            source: "Postgres TIMESTAMPTZ infinity has no jiff::Timestamp representation".into(),
        };
        assert_eq!(
            sanitized_detail(&known),
            Some("Postgres TIMESTAMPTZ infinity has no jiff::Timestamp representation")
        );
        let secret = sqlx::Error::ColumnDecode {
            index: "0".to_owned(),
            source: "invalid value: hunter2-secret".into(),
        };
        assert_eq!(sanitized_detail(&secret), None);
        assert_eq!(sanitized_detail(&sqlx::Error::RowNotFound), None);
        for ok in [
            "BOOL",
            "INT8",
            "TEXT",
            "VARCHAR",
            "BPCHAR",
            "NAME",
            "\"CHAR\"",
            "BYTEA",
            "BYTEA[]",
            "UUID",
            "TIMESTAMPTZ",
            "TIMESTAMPTZ[]",
            "DATE",
            "TIME",
            "JSONB",
            "JSONB[]",
            "TEXT[]",
            "VARCHAR[]",
            "BPCHAR[]",
            "CHAR[]",
            "NAME[]",
            "\"CHAR\"[]",
        ] {
            assert!(check_supported_type("col", ok).is_ok(), "{ok}");
        }
    }
}

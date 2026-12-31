//! Tagged JSON encoding of cursor key values.

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use uuid::Uuid;

use super::base64url::{base64url_decode, base64url_encode};
use super::{MAX_CURSOR_DEPTH, invalid_cursor};
use crate::error::Result;
use crate::value::{ArrayElementType, Value};

/// Tags a value as `["type", payload]` JSON for the cursor.
/// `depth` bounds recursion (array elements); a top-level NULL
/// key is rejected by [`super::payload::validate_key_types`] before tagging, so
/// the `null` tag only ever appears for NULL array elements.
pub(super) fn tag_value(value: &Value, depth: usize) -> Result<serde_json::Value> {
    if depth > MAX_CURSOR_DEPTH {
        return Err(invalid_cursor());
    }
    let tagged = match value {
        Value::Null => serde_json::json!(["null", null]),
        Value::Bool(v) => serde_json::json!(["bool", v]),
        Value::I16(v) => serde_json::json!(["i16", v]),
        Value::I32(v) => serde_json::json!(["i32", v]),
        Value::I64(v) => serde_json::json!(["i64", v]),
        Value::F32(v) => {
            if !v.is_finite() {
                return Err(invalid_cursor());
            }
            serde_json::json!(["f32", v.to_bits()])
        }
        Value::F64(v) => {
            if !v.is_finite() {
                return Err(invalid_cursor());
            }
            serde_json::json!(["f64", v.to_bits()])
        }
        Value::Text(v) => serde_json::json!(["text", v]),
        Value::Bytes(v) => serde_json::json!(["bytes", base64url_encode(v)]),
        Value::Uuid(v) => serde_json::json!(["uuid", v.to_string()]),
        // RFC 3339 / ISO 8601 text: full nanosecond precision,
        // and cursors issued before the jiff migration (offset
        // form `+00:00`) still parse to the same instant.
        Value::Timestamp(v) => serde_json::json!(["timestamp", v.to_string()]),
        Value::Date(v) => serde_json::json!(["date", v.to_string()]),
        Value::Time(v) => serde_json::json!(["time", v.to_string()]),
        Value::Json(v) => {
            // The scanner counts the k-array and tagged-pair
            // levels too, so JSON may nest at most
            // MAX_CURSOR_DEPTH - 2 deep for the issued cursor to
            // remain decodable.
            if json_depth(v) > MAX_CURSOR_DEPTH - 2 {
                return Err(invalid_cursor());
            }
            serde_json::json!(["json", v])
        }
        Value::Array { element, items } => {
            value.validate_array().map_err(|_| invalid_cursor())?;
            let tagged: Vec<serde_json::Value> = items
                .iter()
                .map(|item| tag_value(item, depth + 1))
                .collect::<Result<Vec<_>>>()?;
            serde_json::json!(["array", element.label(), tagged])
        }
    };
    Ok(tagged)
}

/// Inverse of [`tag_value`]. `depth` bounds recursion on forged
/// nested arrays (the raw scanner caps nesting first; this is
/// defense in depth).
pub(super) fn untag_value(tagged: &serde_json::Value, depth: usize) -> Result<Value> {
    if depth > MAX_CURSOR_DEPTH {
        return Err(invalid_cursor());
    }
    let pair = tagged.as_array().ok_or_else(invalid_cursor)?;
    let tag = pair
        .first()
        .and_then(serde_json::Value::as_str)
        .ok_or_else(invalid_cursor)?;
    // Strict arity: ["array", element, items] or [tag, payload];
    // extra elements are rejected, never ignored.
    let expected_len = if tag == "array" { 3 } else { 2 };
    if pair.len() != expected_len {
        return Err(invalid_cursor());
    }
    let payload = pair.get(1).ok_or_else(invalid_cursor)?;
    let value = match tag {
        // NULL array element; a top-level NULL key is rejected by
        // validate_key_types after untagging.
        "null" if payload.is_null() => Value::Null,
        "bool" => Value::Bool(payload.as_bool().ok_or_else(invalid_cursor)?),
        "i16" => Value::I16(
            i16::try_from(payload.as_i64().ok_or_else(invalid_cursor)?)
                .map_err(|_| invalid_cursor())?,
        ),
        "i32" => Value::I32(
            i32::try_from(payload.as_i64().ok_or_else(invalid_cursor)?)
                .map_err(|_| invalid_cursor())?,
        ),
        "i64" => Value::I64(payload.as_i64().ok_or_else(invalid_cursor)?),
        // Floats travel as bit patterns: exact round-trip, no
        // decimal formatting loss.
        "f32" => {
            let bits = u32::try_from(payload.as_u64().ok_or_else(invalid_cursor)?)
                .map_err(|_| invalid_cursor())?;
            let v = f32::from_bits(bits);
            if !v.is_finite() {
                return Err(invalid_cursor());
            }
            Value::F32(v)
        }
        "f64" => {
            let v = f64::from_bits(payload.as_u64().ok_or_else(invalid_cursor)?);
            if !v.is_finite() {
                return Err(invalid_cursor());
            }
            Value::F64(v)
        }
        "text" => Value::Text(payload.as_str().ok_or_else(invalid_cursor)?.to_owned()),
        "bytes" => Value::Bytes(base64url_decode(
            payload.as_str().ok_or_else(invalid_cursor)?,
        )?),
        "uuid" => Value::Uuid(
            payload
                .as_str()
                .and_then(|text| Uuid::parse_str(text).ok())
                .ok_or_else(invalid_cursor)?,
        ),
        // A timestamp must carry an offset (`Z` or `+07:00`):
        // a naive civil datetime is not an instant and is
        // rejected. Any offset is accepted and normalized to
        // the instant it denotes.
        "timestamp" => Value::Timestamp(
            payload
                .as_str()
                .and_then(|text| text.parse::<Timestamp>().ok())
                .ok_or_else(invalid_cursor)?,
        ),
        "date" => Value::Date(
            payload
                .as_str()
                .and_then(|text| text.parse::<Date>().ok())
                .ok_or_else(invalid_cursor)?,
        ),
        "time" => Value::Time(
            payload
                .as_str()
                .and_then(|text| text.parse::<Time>().ok())
                .ok_or_else(invalid_cursor)?,
        ),
        "json" => Value::Json(payload.clone()),
        "array" => {
            let element = match payload.as_str().ok_or_else(invalid_cursor)? {
                "bool" => ArrayElementType::Bool,
                "i16" => ArrayElementType::I16,
                "i32" => ArrayElementType::I32,
                "i64" => ArrayElementType::I64,
                "f32" => ArrayElementType::F32,
                "f64" => ArrayElementType::F64,
                "text" => ArrayElementType::Text,
                "bytes" => ArrayElementType::Bytes,
                "uuid" => ArrayElementType::Uuid,
                "timestamp" => ArrayElementType::Timestamp,
                "date" => ArrayElementType::Date,
                "time" => ArrayElementType::Time,
                "json" => ArrayElementType::Json,
                _ => return Err(invalid_cursor()),
            };
            let items = pair
                .get(2)
                .and_then(serde_json::Value::as_array)
                .ok_or_else(invalid_cursor)?
                .iter()
                .map(|item| untag_value(item, depth + 1))
                .collect::<Result<Vec<_>>>()?;
            // Rejects nested/mismatched elements in forged cursors.
            Value::array(element, items).map_err(|_| invalid_cursor())?
        }
        _ => return Err(invalid_cursor()),
    };
    Ok(value)
}

/// Nesting depth of a JSON value, computed iteratively so a
/// deeply nested ordering value cannot overflow the stack while
/// being measured.
fn json_depth(value: &serde_json::Value) -> usize {
    let mut max_depth = 0_usize;
    let mut stack: Vec<(&serde_json::Value, usize)> = vec![(value, 0)];
    while let Some((current, depth)) = stack.pop() {
        max_depth = max_depth.max(depth);
        if max_depth > MAX_CURSOR_DEPTH {
            return max_depth;
        }
        match current {
            serde_json::Value::Array(items) => {
                stack.extend(items.iter().map(|item| (item, depth + 1)));
            }
            serde_json::Value::Object(map) => {
                stack.extend(map.values().map(|item| (item, depth + 1)));
            }
            _ => {}
        }
    }
    max_depth
}

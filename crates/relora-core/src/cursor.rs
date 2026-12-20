//! Keyset-pagination cursors.
//!
//! A cursor encodes the table name, the ordering columns (with
//! directions), and the last returned row's values for them, as
//! versioned JSON wrapped in base64url. It is value-based: rows
//! inserted or deleted before the cursor position do not shift
//! later pages, unlike offsets.
//!
//! # Cursors are not secret
//!
//! The encoding is **unsigned and unencrypted**: anyone holding a
//! cursor can base64-decode it and read the ordering values, and
//! can forge cursors pointing at arbitrary positions. Treat
//! cursors as untrusted input — decoding validates structure,
//! version, table, ordering match, and value types against the
//! model metadata, and every value is still bound as a parameter,
//! so a forged cursor can only page within rows the query already
//! exposes. Ordering by a sensitive column is rejected (the
//! cursor would disclose its values); never treat a cursor as
//! an authorization token. Error messages never echo cursor
//! contents.
//! Cursors are capped at 4 KiB; ordering values too large to fit
//! are an error rather than an unbounded token.

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use uuid::Uuid;

use crate::condition::{Condition, Direction, Op, Order};
use crate::error::{Error, Result};
use crate::meta::TableMeta;
use crate::value::{ArrayElementType, Value};

/// Cursor format version.
const CURSOR_VERSION: u64 = 2;

/// Maximum encoded cursor length in bytes. Checked before any
/// decoding work so oversized input is rejected fast.
pub(crate) const MAX_CURSOR_BYTES: usize = 4096;

/// Maximum JSON nesting depth inside a cursor payload. The raw
/// scanner enforces this before `serde_json` parsing or untagging
/// recurse, so forged cursors cannot overflow the stack.
const MAX_CURSOR_DEPTH: usize = 32;

/// Generic cursor error; contents are never echoed.
fn invalid_cursor() -> Error {
    Error::invalid_query("invalid pagination cursor")
}

/// Encodes the cursor for `values` (the last row's ordering-column
/// values, in `order` sequence), bound to `table` and `order`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for NULL or non-finite float
/// values (which cannot be ordered reliably), values whose type
/// does not match the column metadata, or an encoded cursor over
/// the 4 KiB cap.
pub(crate) fn encode_cursor(
    table: &TableMeta,
    order: &[Order],
    values: &[Value],
) -> Result<String> {
    if order.len() != values.len() {
        return Err(invalid_cursor());
    }
    validate_key_types(table, order, values)?;
    let ordering: Vec<serde_json::Value> = order
        .iter()
        .map(|term| {
            serde_json::json!([
                term.column,
                match term.direction {
                    Direction::Asc => "asc",
                    Direction::Desc => "desc",
                }
            ])
        })
        .collect();
    let keys: Vec<serde_json::Value> = values
        .iter()
        .map(|value| tag_value(value, 0))
        .collect::<Result<Vec<_>>>()?;
    let payload = serde_json::json!({
        "v": CURSOR_VERSION,
        "t": table.name,
        "o": ordering,
        "k": keys,
    });
    let cursor = base64url_encode(payload.to_string().as_bytes());
    if cursor.len() > MAX_CURSOR_BYTES {
        return Err(Error::invalid_query(
            "pagination cursor exceeds 4 KiB; ordering values are too large to page by",
        ));
    }
    Ok(cursor)
}

/// Checks cursor key values against the model metadata: every
/// ordering column must exist and each value must have the
/// column's declared type (when recorded). A forged cursor with
/// wrong-typed keys is [`Error::InvalidQuery`], never a database
/// type error or a silent mismatch.
fn validate_key_types(table: &TableMeta, order: &[Order], values: &[Value]) -> Result<()> {
    for (term, value) in order.iter().zip(values) {
        let column = table.column(term.column).ok_or_else(invalid_cursor)?;
        // Defense in depth (cursor_order rejects first): a
        // sensitive ordering value must never enter a cursor.
        if column.sensitive() || value.is_null() || !column.ty.matches(value) {
            return Err(invalid_cursor());
        }
        value.validate_array().map_err(|_| invalid_cursor())?;
    }
    Ok(())
}

/// Decodes and validates a cursor against the expected ordering,
/// returning the key values in `order` sequence.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for oversized or malformed
/// cursors, unknown versions, a table or ordering that does not
/// match (a cursor is only valid for the query shape that
/// produced it), or key values whose types do not match the
/// column metadata.
pub(crate) fn decode_cursor(
    cursor: &str,
    table: &TableMeta,
    order: &[Order],
) -> Result<Vec<Value>> {
    if cursor.len() > MAX_CURSOR_BYTES {
        return Err(invalid_cursor());
    }
    let bytes = base64url_decode(cursor)?;
    // Strict shape: exactly the keys v/t/o/k, each once.
    // serde_json::Value would silently collapse duplicate keys
    // and ignore extra ones, so scan the raw object first.
    check_payload_keys(&bytes)?;
    let payload: serde_json::Value =
        serde_json::from_slice(&bytes).map_err(|_| invalid_cursor())?;
    if payload.get("v").and_then(serde_json::Value::as_u64) != Some(CURSOR_VERSION) {
        return Err(invalid_cursor());
    }
    // Bound to the table that produced it: a cursor from another
    // model (even with identical ordering columns) is invalid.
    if payload.get("t").and_then(serde_json::Value::as_str) != Some(table.name) {
        return Err(invalid_cursor());
    }
    let ordering = payload
        .get("o")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(invalid_cursor)?;
    if ordering.len() != order.len() {
        return Err(invalid_cursor());
    }
    for (entry, term) in ordering.iter().zip(order) {
        let pair = entry.as_array().ok_or_else(invalid_cursor)?;
        if pair.len() != 2 {
            return Err(invalid_cursor());
        }
        let column = pair.first().and_then(serde_json::Value::as_str);
        let direction = pair.get(1).and_then(serde_json::Value::as_str);
        let expected = match term.direction {
            Direction::Asc => "asc",
            Direction::Desc => "desc",
        };
        if column != Some(term.column) || direction != Some(expected) {
            return Err(invalid_cursor());
        }
    }
    let keys = payload
        .get("k")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(invalid_cursor)?;
    if keys.len() != order.len() {
        return Err(invalid_cursor());
    }
    let values: Vec<Value> = keys
        .iter()
        .map(|key| untag_value(key, 0))
        .collect::<Result<Vec<_>>>()?;
    validate_key_types(table, order, &values)?;
    Ok(values)
}

/// Builds the expanded keyset predicate for mixed-direction
/// ordering: rows strictly after `values` in `order` sequence.
///
/// For `(a DESC, b ASC, id ASC)` after `(x, y, z)` this renders
/// `(a < x OR (a = x AND b > y) OR (a = x AND b = y AND id > z))`
/// with every value bound. The tuple-comparison shortcut
/// `(a, b, id) > (x, y, z)` only works when all directions agree,
/// hence the expansion.
pub(crate) fn cursor_condition(order: &[Order], values: &[Value]) -> Condition {
    let mut branches: Vec<Condition> = Vec::with_capacity(order.len());
    for (i, term) in order.iter().enumerate() {
        let mut branch = comparison(term, &values[i], true);
        for (j, earlier) in order.iter().enumerate().take(i).rev() {
            branch = comparison(earlier, &values[j], false).and(branch);
        }
        branches.push(branch);
    }
    let mut iter = branches.into_iter();
    // Order is never empty (the primary-key tie-breaker is always
    // appended), but avoid panicking if that invariant changes.
    let first = iter.next().unwrap_or(Condition::In {
        column: "",
        values: Vec::new(),
    });
    iter.fold(first, Condition::or)
}

/// One comparison of the expanded predicate: strict (`>`/`<` by
/// direction) or equality for the leading columns.
fn comparison(term: &Order, value: &Value, strict: bool) -> Condition {
    let op = if strict {
        match term.direction {
            Direction::Asc => Op::Gt,
            Direction::Desc => Op::Lt,
        }
    } else {
        Op::Eq
    };
    Condition::Comparison {
        column: term.column,
        op,
        value: value.clone(),
    }
}

/// Tags a value as `["type", payload]` JSON for the cursor.
/// `depth` bounds recursion (array elements); a top-level NULL
/// key is rejected by [`validate_key_types`] before tagging, so
/// the `null` tag only ever appears for NULL array elements.
fn tag_value(value: &Value, depth: usize) -> Result<serde_json::Value> {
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
fn untag_value(tagged: &serde_json::Value, depth: usize) -> Result<Value> {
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

/// Checks the raw payload is a JSON object with exactly the
/// keys `v`, `t`, `o`, `k`, each appearing once. Runs before
/// `serde_json` parsing, which would collapse duplicates and
/// ignore extras. Only key structure is scanned here; value
/// validity is left to the real parser.
fn check_payload_keys(bytes: &[u8]) -> Result<()> {
    let mut scanner = Scanner { bytes, pos: 0 };
    scanner.skip_ws();
    scanner.expect(b'{')?;
    let mut seen: Vec<String> = Vec::new();
    loop {
        scanner.skip_ws();
        if scanner.eat(b'}') {
            break;
        }
        if !seen.is_empty() {
            scanner.expect(b',')?;
            scanner.skip_ws();
        }
        let key = scanner.string()?;
        if !matches!(key.as_str(), "v" | "t" | "o" | "k") || seen.contains(&key) {
            return Err(invalid_cursor());
        }
        seen.push(key);
        scanner.skip_ws();
        scanner.expect(b':')?;
        scanner.skip_value(0)?;
        scanner.skip_ws();
        if scanner.eat(b'}') {
            break;
        }
    }
    scanner.skip_ws();
    if scanner.pos != bytes.len() || seen.len() != 4 {
        return Err(invalid_cursor());
    }
    Ok(())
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

/// Minimal JSON scanner for [`check_payload_keys`]: walks values
/// without interpreting them.
struct Scanner<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Scanner<'_> {
    fn skip_ws(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        {
            self.pos += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> bool {
        if self.bytes.get(self.pos) == Some(&byte) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.eat(byte) {
            Ok(())
        } else {
            Err(invalid_cursor())
        }
    }

    /// Parses a JSON string, returning its unescaped contents
    /// (keys are short ASCII; `\uXXXX` escapes are decoded so
    /// `"\\u0076"` cannot smuggle a duplicate `v` past the check).
    fn string(&mut self) -> Result<String> {
        self.expect(b'"')?;
        let mut out = String::new();
        loop {
            let byte = *self.bytes.get(self.pos).ok_or_else(invalid_cursor)?;
            self.pos += 1;
            match byte {
                b'"' => return Ok(out),
                b'\\' => {
                    let escape = *self.bytes.get(self.pos).ok_or_else(invalid_cursor)?;
                    self.pos += 1;
                    match escape {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{8}'),
                        b'f' => out.push('\u{c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(invalid_cursor)?;
                            let text = std::str::from_utf8(hex).map_err(|_| invalid_cursor())?;
                            let code =
                                u32::from_str_radix(text, 16).map_err(|_| invalid_cursor())?;
                            self.pos += 4;
                            // Surrogate pairs never spell v/t/o/k;
                            // a lone surrogate is invalid JSON and
                            // the real parser rejects it later.
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        _ => return Err(invalid_cursor()),
                    }
                }
                _ => {
                    // Copy the full UTF-8 sequence for this byte.
                    let start = self.pos - 1;
                    let width = utf8_width(byte);
                    let end = start + width;
                    let text = self
                        .bytes
                        .get(start..end)
                        .and_then(|slice| std::str::from_utf8(slice).ok())
                        .ok_or_else(invalid_cursor)?;
                    out.push_str(text);
                    self.pos = end;
                }
            }
        }
    }

    /// Skips one JSON value of any shape, refusing nesting
    /// deeper than [`MAX_CURSOR_DEPTH`] so a forged cursor with
    /// thousands of `[` is `InvalidQuery`, not a stack overflow.
    fn skip_value(&mut self, depth: usize) -> Result<()> {
        if depth > MAX_CURSOR_DEPTH {
            return Err(invalid_cursor());
        }
        self.skip_ws();
        match self.bytes.get(self.pos) {
            Some(b'"') => {
                self.string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.eat(b'}') {
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    self.string()?;
                    self.skip_ws();
                    self.expect(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.eat(b'}') {
                        return Ok(());
                    }
                    self.expect(b',')?;
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.eat(b']') {
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    if self.eat(b']') {
                        return Ok(());
                    }
                    self.expect(b',')?;
                }
            }
            Some(_) => {
                // Number / true / false / null: consume up to a
                // structural delimiter; the real parser validates.
                while self.bytes.get(self.pos).is_some_and(|byte| {
                    !matches!(byte, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r')
                }) {
                    self.pos += 1;
                }
                Ok(())
            }
            None => Err(invalid_cursor()),
        }
    }
}

/// Width of the UTF-8 sequence starting with `byte`.
fn utf8_width(byte: u8) -> usize {
    match byte {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

/// Base64url alphabet (RFC 4648 §5), no padding.
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Encodes bytes as unpadded base64url.
fn base64url_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let mut buf = [0_u8; 3];
        buf[..chunk.len()].copy_from_slice(chunk);
        let n = (u32::from(buf[0]) << 16) | (u32::from(buf[1]) << 8) | u32::from(buf[2]);
        out.push(char::from(ALPHABET[(n >> 18) as usize & 63]));
        out.push(char::from(ALPHABET[(n >> 12) as usize & 63]));
        if chunk.len() > 1 {
            out.push(char::from(ALPHABET[(n >> 6) as usize & 63]));
        }
        if chunk.len() > 2 {
            out.push(char::from(ALPHABET[n as usize & 63]));
        }
    }
    out
}

/// Reverse base64url alphabet: byte -> 6-bit value, `0xFF` for
/// invalid bytes. Const-built so decoding is a table lookup per
/// byte, not a linear scan.
#[allow(clippy::cast_possible_truncation)] // i < 64 by construction
const DECODE_TABLE: [u8; 256] = {
    let mut table = [0xFF_u8; 256];
    let mut i = 0;
    while i < ALPHABET.len() {
        table[ALPHABET[i] as usize] = i as u8;
        i += 1;
    }
    table
};

/// Decodes unpadded base64url, rejecting invalid input.
fn base64url_decode(text: &str) -> Result<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 == 1 {
        return Err(invalid_cursor());
    }
    let mut values = Vec::with_capacity(bytes.len());
    for byte in bytes {
        let value = DECODE_TABLE[usize::from(*byte)];
        if value == 0xFF {
            return Err(invalid_cursor());
        }
        values.push(value);
    }
    let mut out = Vec::with_capacity(values.len() / 4 * 3 + 3);
    for chunk in values.chunks(4) {
        let mut buf = [0_u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        let n = (u32::from(buf[0]) << 18)
            | (u32::from(buf[1]) << 12)
            | (u32::from(buf[2]) << 6)
            | u32::from(buf[3]);
        out.push(u8::try_from((n >> 16) & 0xff).map_err(|_| invalid_cursor())?);
        if chunk.len() > 2 {
            out.push(u8::try_from((n >> 8) & 0xff).map_err(|_| invalid_cursor())?);
        }
        if chunk.len() > 3 {
            out.push(u8::try_from(n & 0xff).map_err(|_| invalid_cursor())?);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{ColumnFlags, ColumnMeta, ColumnType};

    const COLUMNS: &[ColumnMeta] = &[
        ColumnMeta::with_type("age", "age", ColumnFlags::NONE, ColumnType::I32),
        ColumnMeta::with_type("email", "email", ColumnFlags::NONE, ColumnType::Text),
        ColumnMeta::with_type("id", "id", ColumnFlags::NONE, ColumnType::I64),
        ColumnMeta::with_type("score", "score", ColumnFlags::NONE, ColumnType::F64),
    ];
    const TABLE: TableMeta = TableMeta {
        name: "users",
        columns: COLUMNS,
    };
    const OTHER_TABLE: TableMeta = TableMeta {
        name: "admins",
        columns: COLUMNS,
    };
    const ANY_COLUMNS: &[ColumnMeta] = &[ColumnMeta::new("id", "id")];
    const ANY_TABLE: TableMeta = TableMeta {
        name: "things",
        columns: ANY_COLUMNS,
    };

    fn order() -> Vec<Order> {
        vec![
            Order {
                column: "age",
                direction: Direction::Desc,
            },
            Order {
                column: "email",
                direction: Direction::Asc,
            },
            Order {
                column: "id",
                direction: Direction::Asc,
            },
        ]
    }

    #[test]
    fn cursor_round_trip_all_types() {
        let values = vec![
            Value::I32(36),
            Value::Text("ada@example.com".to_owned()),
            Value::I64(7),
        ];
        let cursor = encode_cursor(&TABLE, &order(), &values).unwrap();
        // Not secret: base64url is an encoding, not encryption.
        // The plaintext is recoverable by anyone holding the cursor.
        let decoded = String::from_utf8(base64url_decode(&cursor).unwrap()).unwrap();
        assert!(decoded.contains("ada@example.com"), "{decoded}");
        assert_eq!(decode_cursor(&cursor, &TABLE, &order()).unwrap(), values);

        // Unknown-typed column accepts every value shape.
        let single = vec![Order {
            column: "id",
            direction: Direction::Asc,
        }];
        for value in [
            Value::Bool(true),
            Value::I16(-3),
            Value::F32(1.5),
            Value::F64(-2.25),
            Value::Bytes(vec![0, 159, 255]),
            Value::Uuid(Uuid::from_u128(9)),
            Value::Timestamp(Timestamp::new(1_700_000_000, 123).unwrap()),
            Value::Date(Date::new(2026, 12, 21).unwrap()),
            Value::Time(Time::new(6, 30, 0, 5).unwrap()),
            Value::Json(serde_json::json!({"k": [1, "x"]})),
            Value::array(ArrayElementType::Text, vec![Value::Text("a".to_owned())]).unwrap(),
        ] {
            let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&value)).unwrap();
            assert_eq!(
                decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
                vec![value],
                "round trip failed"
            );
        }
    }

    #[test]
    fn cursor_temporal_text_forms() {
        // Offsets normalize to the instant they denote, and the
        // pre-jiff offset form (`+00:00`) still decodes.
        let utc = untag_value(
            &serde_json::json!(["timestamp", "2026-12-21T03:00:00.123456789+00:00"]),
            0,
        )
        .unwrap();
        let jakarta = untag_value(
            &serde_json::json!(["timestamp", "2026-12-21T10:00:00.123456789+07:00"]),
            0,
        )
        .unwrap();
        assert_eq!(utc, jakarta);
        assert_eq!(
            utc,
            Value::Timestamp("2026-12-21T03:00:00.123456789Z".parse().unwrap())
        );
        // A naive civil datetime is not an instant: rejected.
        assert!(untag_value(&serde_json::json!(["timestamp", "2026-12-21T03:00:00"]), 0).is_err());
        assert!(untag_value(&serde_json::json!(["timestamp", "infinity"]), 0).is_err());
        // Date/time text forms, including invalid calendar dates.
        assert_eq!(
            untag_value(&serde_json::json!(["date", "2024-02-29"]), 0).unwrap(),
            Value::Date(Date::new(2024, 2, 29).unwrap())
        );
        assert!(untag_value(&serde_json::json!(["date", "2023-02-29"]), 0).is_err());
        assert_eq!(
            untag_value(&serde_json::json!(["time", "23:59:59.999999999"]), 0).unwrap(),
            Value::Time(Time::new(23, 59, 59, 999_999_999).unwrap())
        );
        assert!(untag_value(&serde_json::json!(["time", "24:00:00"]), 0).is_err());
    }

    #[test]
    fn cursor_rejects_garbage_wrong_table_ordering_and_types() {
        for bad in ["", "!!!", "a", "eyJ2IjoyfQ"] {
            assert!(decode_cursor(bad, &TABLE, &order()).is_err(), "{bad:?}");
        }
        let values = vec![Value::I32(1), Value::Text("x".to_owned()), Value::I64(2)];
        let cursor = encode_cursor(&TABLE, &order(), &values).unwrap();
        // Bound to its table.
        assert!(decode_cursor(&cursor, &OTHER_TABLE, &order()).is_err());
        // Bound to its ordering.
        let mut other = order();
        other[0].direction = Direction::Asc;
        assert!(decode_cursor(&cursor, &TABLE, &other).is_err());
        // Wrong-typed keys (forged or mismatched) are InvalidQuery.
        let wrong = vec![
            Value::Text("36".to_owned()),
            Value::Text("x".to_owned()),
            Value::I64(2),
        ];
        assert!(encode_cursor(&TABLE, &order(), &wrong).is_err());
        // Forge one by hand: correct table/order, text where the
        // age column is i32.
        let forged_payload = serde_json::json!({
            "v": CURSOR_VERSION,
            "t": "users",
            "o": [["age", "desc"], ["email", "asc"], ["id", "asc"]],
            "k": [["text", "36"], ["text", "x"], ["i64", 2]],
        });
        let forged = base64url_encode(forged_payload.to_string().as_bytes());
        let err = decode_cursor(&forged, &TABLE, &order()).unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
        // NULL and non-finite keys cannot be encoded.
        assert!(encode_cursor(&TABLE, &order(), &[Value::Null, Value::Null, Value::Null]).is_err());
        let single = vec![Order {
            column: "score",
            direction: Direction::Asc,
        }];
        assert!(encode_cursor(&TABLE, &single, &[Value::F64(f64::NAN)]).is_err());
    }

    #[test]
    fn cursor_rejects_duplicate_extra_and_misshapen_keys() {
        let forge = |payload: &str| base64url_encode(payload.as_bytes());
        let valid = r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#;
        assert!(decode_cursor(&forge(valid), &TABLE, &order()).is_ok());
        for bad in [
            // Duplicate key (serde_json would keep the last).
            r#"{"v":2,"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Duplicate smuggled via unicode escape.
            r#"{"v":2,"\u0076":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Extra key.
            r#"{"v":2,"t":"users","x":1,"o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Missing key.
            r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]]}"#,
            // Ordering entry with an extra element.
            r#"{"v":2,"t":"users","o":[["age","desc","x"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Tagged key with an extra element.
            r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1,9],["text","x"],["i64",2]]}"#,
            // Trailing garbage after the object.
            r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}x"#,
        ] {
            assert!(
                decode_cursor(&forge(bad), &TABLE, &order()).is_err(),
                "must reject: {bad}"
            );
        }
    }

    #[test]
    fn cursor_rejects_sensitive_ordering_columns() {
        const SENSITIVE_COLUMNS: &[ColumnMeta] = &[
            ColumnMeta::with_type("secret", "secret", ColumnFlags::SENSITIVE, ColumnType::Text),
            ColumnMeta::with_type("id", "id", ColumnFlags::NONE, ColumnType::I64),
        ];
        const SENSITIVE_TABLE: TableMeta = TableMeta {
            name: "vault",
            columns: SENSITIVE_COLUMNS,
        };
        let order = vec![Order {
            column: "secret",
            direction: Direction::Asc,
        }];
        // Neither encode nor decode lets a sensitive value into
        // a cursor.
        assert!(
            encode_cursor(
                &SENSITIVE_TABLE,
                &order,
                &[Value::Text("hunter2".to_owned())]
            )
            .is_err()
        );
        let forged = base64url_encode(
            serde_json::json!({
                "v": CURSOR_VERSION,
                "t": "vault",
                "o": [["secret", "asc"]],
                "k": [["text", "hunter2"]],
            })
            .to_string()
            .as_bytes(),
        );
        assert!(decode_cursor(&forged, &SENSITIVE_TABLE, &order).is_err());
    }

    #[test]
    fn cursor_length_cap() {
        // Oversized input is rejected before decoding.
        let huge = "A".repeat(MAX_CURSOR_BYTES + 1);
        assert!(decode_cursor(&huge, &TABLE, &order()).is_err());
        // Ordering values too large to fit are an encode error.
        let values = vec![Value::I32(1), Value::Text("x".repeat(8192)), Value::I64(2)];
        assert!(encode_cursor(&TABLE, &order(), &values).is_err());
    }

    #[test]
    fn expanded_predicate_mixed_directions() {
        let values = vec![
            Value::I32(36),
            Value::Text("ada@example.com".to_owned()),
            Value::I64(7),
        ];
        let condition = cursor_condition(&order(), &values);
        let mut params = Vec::new();
        let mut sql = String::new();
        condition.write_sql(&mut sql, &mut params).unwrap();
        assert_eq!(
            sql,
            "((\"age\" < $1 OR (\"age\" = $2 AND \"email\" > $3)) OR \
             (\"age\" = $4 AND (\"email\" = $5 AND \"id\" > $6)))"
        );
        assert_eq!(params.len(), 6);
    }

    #[test]
    fn cursor_array_null_elements_round_trip() {
        let single = vec![Order {
            column: "id",
            direction: Direction::Asc,
        }];
        // NULL elements inside an array ordering value round-trip
        // via the null tag.
        let value = Value::array(
            ArrayElementType::Text,
            vec![Value::Text("a".to_owned()), Value::Null, Value::Null],
        )
        .unwrap();
        let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&value)).unwrap();
        assert_eq!(
            decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
            vec![value]
        );
        // A forged top-level NULL key is still rejected, as is a
        // null tag with a non-null payload.
        for forged in [
            serde_json::json!({"v": 2, "t": "things", "o": [["id", "asc"]],
                               "k": [["null", null]]}),
            serde_json::json!({"v": 2, "t": "things", "o": [["id", "asc"]],
                               "k": [["array", "text", [["null", 1]]]]}),
        ] {
            let forged = base64url_encode(forged.to_string().as_bytes());
            let err = decode_cursor(&forged, &ANY_TABLE, &single).unwrap_err();
            assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
        }
    }

    #[test]
    fn cursor_deep_nesting_is_invalid_query_not_stack_overflow() {
        // ~1,400 nested arrays fit the 4 KiB cap after base64;
        // without a depth cap the scanner recursed per level and
        // overflowed small stacks. Run on a 128 KiB stack to prove
        // the cap, not the stack size, is what saves us.
        let depth = 1400;
        let payload = format!(
            "{{\"v\":2,\"t\":\"things\",\"o\":[[\"id\",\"asc\"]],\"k\":{}{}}}",
            "[".repeat(depth),
            "]".repeat(depth)
        );
        let cursor = base64url_encode(payload.as_bytes());
        assert!(cursor.len() <= MAX_CURSOR_BYTES, "{}", cursor.len());
        let handle = std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || {
                let single = vec![Order {
                    column: "id",
                    direction: Direction::Asc,
                }];
                decode_cursor(&cursor, &ANY_TABLE, &single)
            })
            .unwrap();
        let err = handle.join().unwrap().unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");

        // Deeply nested JSON ordering values are refused at
        // encode time (so no undecodable cursor is issued);
        // moderately nested JSON still round-trips.
        let single = vec![Order {
            column: "id",
            direction: Direction::Asc,
        }];
        let mut deep = serde_json::json!(1);
        for _ in 0..(MAX_CURSOR_DEPTH + 8) {
            deep = serde_json::json!([deep]);
        }
        assert!(encode_cursor(&ANY_TABLE, &single, &[Value::Json(deep)]).is_err());
        // Boundary: JSON nested exactly to the encode limit
        // still round-trips through the scanner cap.
        let mut boundary = serde_json::json!(1);
        for _ in 0..(MAX_CURSOR_DEPTH - 2) {
            boundary = serde_json::json!([boundary]);
        }
        let boundary = Value::Json(boundary);
        let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&boundary)).unwrap();
        assert_eq!(
            decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
            vec![boundary]
        );
        let shallow = Value::Json(serde_json::json!({"a": [[[{"b": [1, null]}]]]}));
        let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&shallow)).unwrap();
        assert_eq!(
            decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
            vec![shallow]
        );
    }

    #[test]
    fn base64url_round_trip() {
        for bytes in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            let encoded = base64url_encode(bytes);
            assert_eq!(base64url_decode(&encoded).unwrap(), bytes);
        }
        assert_eq!(base64url_encode(b"foobar"), "Zm9vYmFy");
        assert!(base64url_decode("Zm9v YmFy").is_err());
        assert!(base64url_decode("Z").is_err());
        assert!(base64url_decode("Zm9v+YmFy").is_err());
    }
}

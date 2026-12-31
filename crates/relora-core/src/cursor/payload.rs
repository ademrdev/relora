//! Cursor payload encode/decode and the keyset predicate.

use super::base64url::{base64url_decode, base64url_encode};
use super::scanner::check_payload_keys;
use super::tagged::{tag_value, untag_value};
use super::{CURSOR_VERSION, MAX_CURSOR_BYTES, invalid_cursor};
use crate::condition::{Condition, Direction, Op, Order};
use crate::error::{Error, Result};
use crate::meta::TableMeta;
use crate::value::Value;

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
pub(super) fn validate_key_types(
    table: &TableMeta,
    order: &[Order],
    values: &[Value],
) -> Result<()> {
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

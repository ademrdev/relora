//! Decoding SQLite rows by storage class (raw rows, bare
//! value lists for the index-decode fast path, and models
//! coerced through column metadata).

use relora_core::{Dialect, Error, Model, RawRow, Result, Value};
use sqlx::sqlite::SqliteRow;
use sqlx::{Column as _, Row as _, TypeInfo as _, ValueRef as _};

use super::map_error;

/// Decodes one raw row by storage class: `INTEGER` → `I64`,
/// `REAL` → `F64`, `TEXT` → `Text`, `BLOB` → `Bytes`, `NULL` →
/// `Null`. Model decoding coerces from there via metadata.
pub(crate) fn decode_row(row: &SqliteRow) -> Result<RawRow> {
    let mut columns = Vec::with_capacity(row.len());
    for (index, column) in row.columns().iter().enumerate() {
        let value = decode_value(row, index, column.name())?;
        columns.push((column.name().to_owned(), value));
    }
    Ok(RawRow::new(columns))
}

/// Decodes one row into just its values, in column order: the
/// index-decode fast path for model-shaped fetches, where the
/// caller knows the column order from metadata and cloning
/// every column name into a [`RawRow`] would be pure
/// overhead. Storage-class decoding and errors are exactly
/// [`decode_row`]'s — both funnel through `decode_value`.
pub(crate) fn decode_values(row: &SqliteRow) -> Result<Vec<Value>> {
    let mut values = Vec::with_capacity(row.len());
    for (index, column) in row.columns().iter().enumerate() {
        values.push(decode_value(row, index, column.name())?);
    }
    Ok(values)
}

/// Decodes one column by storage class; `name` is borrowed
/// for the unsupported-storage-class error only.
fn decode_value(row: &SqliteRow, index: usize, name: &str) -> Result<Value> {
    let raw = row
        .try_get_raw(index)
        .map_err(|err| map_error("decode row", err))?;
    if raw.is_null() {
        return Ok(Value::Null);
    }
    let value = match raw.type_info().name() {
        "INTEGER" | "BOOLEAN" => Value::I64(
            row.try_get::<i64, _>(index)
                .map_err(|err| map_error("decode row", err))?,
        ),
        "REAL" => Value::F64(
            row.try_get::<f64, _>(index)
                .map_err(|err| map_error("decode row", err))?,
        ),
        "TEXT" | "DATE" | "TIME" | "DATETIME" => Value::Text(
            row.try_get::<String, _>(index)
                .map_err(|err| map_error("decode row", err))?,
        ),
        "BLOB" => Value::Bytes(
            row.try_get::<Vec<u8>, _>(index)
                .map_err(|err| map_error("decode row", err))?,
        ),
        other => {
            return Err(Error::decode(
                name.to_owned(),
                format!("unsupported sqlite storage class {other}"),
            ));
        }
    };
    Ok(value)
}

/// Decodes one row into model `M` by column index, coercing
/// each value in place through the model's column metadata
/// (bool/timestamp/uuid/json text and integer storage map
/// back to their Relora types).
pub(crate) fn decode_model<M: Model>(row: &SqliteRow) -> Result<M> {
    let values =
        relora_core::model::coerce_model_values(Dialect::Sqlite, &M::TABLE, decode_values(row)?)?;
    M::from_values(values)
}

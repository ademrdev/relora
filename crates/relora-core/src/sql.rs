//! SQL generation primitives shared by the builder and Active
//! Record layers.
//!
//! All values are bound as `$n` parameters; identifiers are
//! validated and double-quoted. These functions are pure: same
//! inputs, same SQL and parameter list, which keeps them unit
//! testable without a database.

use std::fmt::Write as _;

use crate::condition::{Condition, Order};
use crate::error::{Error, Result};
use crate::meta::TableMeta;
use crate::value::Value;

/// Maximum identifier length in bytes. Postgres truncates
/// identifiers at 63 bytes, which would silently alias distinct
/// long names, so longer names are rejected instead.
pub const MAX_IDENTIFIER_BYTES: usize = 63;

/// Validates and double-quotes an identifier (table or column name).
///
/// Only `[A-Za-z_][A-Za-z0-9_]*` up to
/// [`MAX_IDENTIFIER_BYTES`] bytes is accepted. Model metadata comes
/// from derive attributes, so anything else is a bug or an injection
/// attempt and is rejected rather than escaped. The error does not
/// echo the rejected name.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for empty, over-long, or
/// non-identifier names.
pub fn quote_ident(name: &str) -> Result<String> {
    let mut chars = name.chars();
    let valid = name.len() <= MAX_IDENTIFIER_BYTES
        && match chars.next() {
            Some(first) => {
                (first.is_ascii_alphabetic() || first == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            }
            None => false,
        };
    if valid {
        Ok(format!("\"{name}\""))
    } else {
        Err(Error::invalid_query(format!(
            "invalid SQL identifier ({} bytes): expected [A-Za-z_][A-Za-z0-9_]* up to {MAX_IDENTIFIER_BYTES} bytes",
            name.len()
        )))
    }
}

/// Validates that every assigned column belongs to `table`.
fn check_columns_belong(table: &TableMeta, values: &[(&'static str, Value)]) -> Result<()> {
    for (name, _) in values {
        if table.column(name).is_none() {
            return Err(Error::invalid_query(format!(
                "column {name} does not belong to table {}",
                table.name
            )));
        }
    }
    Ok(())
}

/// Comma-separated quoted column list for `SELECT` / `RETURNING`,
/// in metadata order.
pub(crate) fn column_list(table: &TableMeta) -> Result<String> {
    let mut out = String::new();
    for (i, column) in table.columns.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&quote_ident(column.name)?);
    }
    Ok(out)
}

/// Builds a `SELECT <columns> FROM <table>` with optional filters,
/// ordering, and bound `LIMIT`/`OFFSET`.
///
/// Returns the SQL and its parameter values in placeholder order.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers.
pub fn select_sql(
    table: &TableMeta,
    conditions: &[Condition],
    order: &[Order],
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<(String, Vec<Value>)> {
    let mut params: Vec<Value> = Vec::new();
    let mut sql = format!(
        "SELECT {} FROM {}",
        column_list(table)?,
        quote_ident(table.name)?
    );
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    if !order.is_empty() {
        sql.push_str(" ORDER BY ");
        for (i, term) in order.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&term.to_sql()?);
        }
    }
    if let Some(limit) = limit {
        params.push(limit_value(limit)?);
        let _ = write!(sql, " LIMIT ${}", params.len());
    }
    if let Some(offset) = offset {
        params.push(limit_value(offset)?);
        let _ = write!(sql, " OFFSET ${}", params.len());
    }
    Ok((sql, params))
}

/// Converts a limit/offset to a bindable `i64`, rejecting overflow.
pub(crate) fn limit_value(n: u64) -> Result<Value> {
    i64::try_from(n)
        .map(Value::I64)
        .map_err(|_| Error::invalid_query("limit/offset exceeds i64 range"))
}

/// Builds an `INSERT` for the given column values.
///
/// With no values this renders `INSERT INTO t DEFAULT VALUES`.
/// `returning` appends `RETURNING <all columns>` so the caller can
/// decode the stored row (generated keys, defaults, timestamps).
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid or duplicate
/// identifiers, or a column that does not belong to `table`.
pub fn insert_sql(
    table: &TableMeta,
    values: &[(&'static str, Value)],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    check_unique_columns(values)?;
    check_columns_belong(table, values)?;
    let mut sql = format!("INSERT INTO {}", quote_ident(table.name)?);
    let mut params: Vec<Value> = Vec::with_capacity(values.len());
    if values.is_empty() {
        sql.push_str(" DEFAULT VALUES");
    } else {
        sql.push_str(" (");
        for (i, (name, _)) in values.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&quote_ident(name)?);
        }
        sql.push_str(") VALUES (");
        for (i, (_, value)) in values.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            params.push(value.clone());
            let _ = write!(sql, "${}", params.len());
        }
        sql.push(')');
    }
    if returning {
        sql.push_str(" RETURNING ");
        sql.push_str(&column_list(table)?);
    }
    Ok((sql, params))
}

/// Builds an `UPDATE ... SET ... WHERE <conditions>`.
///
/// Assignment placeholders come first; condition placeholders
/// continue after them. `returning` appends
/// `RETURNING <all columns>`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when there is nothing to set, or
/// for invalid or duplicate identifiers, or a column that does not
/// belong to `table`.
pub fn update_sql(
    table: &TableMeta,
    sets: &[(&'static str, Value)],
    conditions: &[Condition],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    if sets.is_empty() {
        return Err(Error::invalid_query("update has no fields to set"));
    }
    check_unique_columns(sets)?;
    check_columns_belong(table, sets)?;
    let mut params: Vec<Value> = Vec::with_capacity(sets.len());
    let mut sql = format!("UPDATE {} SET ", quote_ident(table.name)?);
    for (i, (name, value)) in sets.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&quote_ident(name)?);
        params.push(value.clone());
        let _ = write!(sql, " = ${}", params.len());
    }
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    if returning {
        sql.push_str(" RETURNING ");
        sql.push_str(&column_list(table)?);
    }
    Ok((sql, params))
}

/// Builds a `DELETE FROM <table> WHERE <conditions>`, optionally
/// with `RETURNING <all columns>`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers.
pub fn delete_sql(
    table: &TableMeta,
    conditions: &[Condition],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    let mut params: Vec<Value> = Vec::new();
    let mut sql = format!("DELETE FROM {}", quote_ident(table.name)?);
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    if returning {
        sql.push_str(" RETURNING ");
        sql.push_str(&column_list(table)?);
    }
    Ok((sql, params))
}

/// Rejects duplicate column names in an assignment list.
fn check_unique_columns(values: &[(&'static str, Value)]) -> Result<()> {
    for (i, (name, _)) in values.iter().enumerate() {
        if values[..i].iter().any(|(seen, _)| seen == name) {
            return Err(Error::invalid_query(format!(
                "duplicate column {name} in assignment list"
            )));
        }
    }
    Ok(())
}

mod types;

#[cfg(test)]
mod tests;

pub use types::{AssertSqlSafe, OwnedSql, Sql, SqlProvenance};

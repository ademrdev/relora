//! SQL generation primitives shared by the builder and Active
//! Record layers.
//!
//! All values are bound parameters (`$n` on Postgres, `?` on
//! SQLite); identifiers are validated and double-quoted. These
//! functions are pure: same inputs, same SQL and parameter list,
//! which keeps them unit testable without a database. The plain
//! names render Postgres; the `_for` variants take a
//! [`Dialect`].

use crate::condition::{Condition, Order};
use crate::dialect::Dialect;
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
    let mut out = String::with_capacity(name.len() + 2);
    write_quoted_ident(&mut out, name)?;
    Ok(out)
}

/// Appends the validated, double-quoted identifier to `out`
/// without an intermediate allocation; see [`quote_ident`]
/// for the validation rule.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for empty, over-long, or
/// non-identifier names.
pub(crate) fn write_quoted_ident(out: &mut String, name: &str) -> Result<()> {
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
        out.push('"');
        out.push_str(name);
        out.push('"');
        Ok(())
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
    let mut out = String::with_capacity(column_list_len(table));
    write_column_list(&mut out, table)?;
    Ok(out)
}

/// Upper bound on [`column_list`]'s rendered length (quoted
/// names plus `", "` separators), for sizing statement
/// strings up front.
fn column_list_len(table: &TableMeta) -> usize {
    table
        .columns
        .iter()
        .map(|column| column.name.len() + 4)
        .sum()
}

/// [`column_list`] appended to `out` without an intermediate
/// allocation.
fn write_column_list(out: &mut String, table: &TableMeta) -> Result<()> {
    for (i, column) in table.columns.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        write_quoted_ident(out, column.name)?;
    }
    Ok(())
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
    select_sql_for(Dialect::Postgres, table, conditions, order, limit, offset)
}

/// Like [`select_sql`], rendering for `dialect`. SQLite requires
/// a `LIMIT` before `OFFSET`, so an offset without a limit
/// renders `LIMIT -1 OFFSET ?` there.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers.
pub fn select_sql_for(
    dialect: Dialect,
    table: &TableMeta,
    conditions: &[Condition],
    order: &[Order],
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<(String, Vec<Value>)> {
    let mut params: Vec<Value> = Vec::new();
    // Headroom for WHERE/ORDER BY/LIMIT so the common
    // filtered select renders without regrowing; condition
    // rendering reserves more precisely for large `IN` lists.
    let mut sql = String::with_capacity(column_list_len(table) + table.name.len() + 96);
    sql.push_str("SELECT ");
    write_column_list(&mut sql, table)?;
    sql.push_str(" FROM ");
    write_quoted_ident(&mut sql, table.name)?;
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        Condition::write_all_into(dialect, conditions, &mut sql, &mut params)?;
    }
    if !order.is_empty() {
        sql.push_str(" ORDER BY ");
        for (i, term) in order.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            term.write_sql_into(dialect, &mut sql)?;
        }
    }
    write_limit_offset(&mut sql, &mut params, dialect, limit, offset)?;
    Ok((sql, params))
}

/// Appends bound `LIMIT`/`OFFSET` for `dialect`. SQLite rejects
/// `OFFSET` without `LIMIT`, so it gets `LIMIT -1` (no limit)
/// there; Postgres renders exactly what was asked for.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when a value exceeds `i64`.
pub(crate) fn write_limit_offset(
    sql: &mut String,
    params: &mut Vec<Value>,
    dialect: Dialect,
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<()> {
    if let Some(limit) = limit {
        params.push(limit_value(limit)?);
        sql.push_str(" LIMIT ");
        dialect.write_placeholder(sql, params.len());
    } else if offset.is_some() && dialect == Dialect::Sqlite {
        sql.push_str(" LIMIT -1");
    }
    if let Some(offset) = offset {
        params.push(limit_value(offset)?);
        sql.push_str(" OFFSET ");
        dialect.write_placeholder(sql, params.len());
    }
    Ok(())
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
    insert_sql_for(Dialect::Postgres, table, values, returning)
}

/// Like [`insert_sql`], rendering for `dialect` (`RETURNING` is
/// supported by both Postgres and SQLite >= 3.35).
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid or duplicate
/// identifiers, or a column that does not belong to `table`.
pub fn insert_sql_for(
    dialect: Dialect,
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
            dialect.write_placeholder(&mut sql, params.len());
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
    update_sql_for(Dialect::Postgres, table, sets, conditions, returning)
}

/// Like [`update_sql`], rendering for `dialect`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when there is nothing to set, or
/// for invalid or duplicate identifiers, or a column that does not
/// belong to `table`.
pub fn update_sql_for(
    dialect: Dialect,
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
        sql.push_str(" = ");
        dialect.write_placeholder(&mut sql, params.len());
    }
    let filters = Condition::write_all_for(dialect, conditions, &mut params)?;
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
    delete_sql_for(Dialect::Postgres, table, conditions, returning)
}

/// Like [`delete_sql`], rendering for `dialect`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers.
pub fn delete_sql_for(
    dialect: Dialect,
    table: &TableMeta,
    conditions: &[Condition],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    let mut params: Vec<Value> = Vec::new();
    let mut sql = format!("DELETE FROM {}", quote_ident(table.name)?);
    let filters = Condition::write_all_for(dialect, conditions, &mut params)?;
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

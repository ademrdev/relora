//! Multi-row insert and upsert statement builders.

use std::fmt::Write as _;

use super::{Assignment, check_column, write_assignments};
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::meta::TableMeta;
use crate::sql::{column_list, quote_ident};
use crate::value::Value;

/// Builds a multi-row `INSERT` with `RETURNING <all columns>`.
///
/// Rows may omit different defaulted columns: the column list is
/// the union (in metadata order) and omitted cells render as the
/// `DEFAULT` keyword, so each row's database defaults still apply.
/// At least one row with at least one column is required; callers
/// handle the all-defaults case separately.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for no rows, an empty column
/// union, or unknown/duplicate columns within a row.
pub(crate) fn insert_many_sql(
    dialect: Dialect,
    table: &TableMeta,
    rows: &[Vec<(&'static str, Value)>],
) -> Result<(String, Vec<Value>)> {
    if rows.is_empty() {
        return Err(Error::invalid_query("insert_many has no rows"));
    }
    for row in rows {
        for (i, (name, _)) in row.iter().enumerate() {
            check_column(table, name)?;
            if row[..i].iter().any(|(seen, _)| seen == name) {
                return Err(Error::invalid_query(format!(
                    "duplicate column {name} in assignment list"
                )));
            }
        }
    }
    let columns: Vec<&'static str> = table
        .columns
        .iter()
        .map(|column| column.name)
        .filter(|name| rows.iter().any(|row| row.iter().any(|(n, _)| n == name)))
        .collect();
    if columns.is_empty() {
        return Err(Error::invalid_query(
            "insert_many rows have no columns to insert",
        ));
    }
    let mut sql = format!("INSERT INTO {} (", quote_ident(table.name)?);
    for (i, name) in columns.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&quote_ident(name)?);
    }
    sql.push_str(") VALUES ");
    let mut params: Vec<Value> = Vec::new();
    for (r, row) in rows.iter().enumerate() {
        if r > 0 {
            sql.push_str(", ");
        }
        sql.push('(');
        for (i, name) in columns.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            match row.iter().find(|(n, _)| n == name) {
                Some((_, value)) => {
                    params.push(value.clone());
                    dialect.write_placeholder(&mut sql, params.len());
                }
                // SQLite has no DEFAULT keyword inside VALUES;
                // the bulk layer groups SQLite rows by column
                // set so omitted cells never reach here. This
                // branch is Postgres-only in practice and stays
                // a hard error if a future caller forgets.
                None if dialect == Dialect::Sqlite => {
                    return Err(Error::invalid_query(
                        "sqlite multi-row insert cannot omit a column per-row; group rows by column set",
                    ));
                }
                None => sql.push_str("DEFAULT"),
            }
        }
        sql.push(')');
    }
    sql.push_str(" RETURNING ");
    sql.push_str(&column_list(table)?);
    Ok((sql, params))
}

/// Conflict action for [`upsert_sql`].
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ConflictAction {
    /// `DO NOTHING`.
    DoNothing,
    /// `DO UPDATE SET <assignments>`.
    DoUpdate(Vec<Assignment>),
}

/// Builds an `INSERT ... ON CONFLICT (<column>) [WHERE
/// <soft-delete> IS NULL] DO ... RETURNING <all columns>` upsert.
///
/// When the model is soft-deletable, the conflict target carries
/// the partial-index predicate `WHERE "deleted_at" IS NULL`, so a
/// trashed row never blocks re-inserting the same unique value.
/// The schema must have a matching partial unique index.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for unknown columns, an empty
/// `DO UPDATE` assignment list, or invalid identifiers.
pub(crate) fn upsert_sql(
    dialect: Dialect,
    table: &TableMeta,
    values: &[(&'static str, Value)],
    conflict_column: &'static str,
    action: &ConflictAction,
) -> Result<(String, Vec<Value>)> {
    check_column(table, conflict_column)?;
    let (mut sql, mut params) = crate::sql::insert_sql_for(dialect, table, values, false)?;
    // insert_sql does not validate against metadata; do it here.
    for (name, _) in values {
        check_column(table, name)?;
    }
    let _ = write!(sql, " ON CONFLICT ({})", quote_ident(conflict_column)?);
    if let Some(column) = table.soft_delete_column() {
        let _ = write!(sql, " WHERE {} IS NULL", quote_ident(column.name)?);
    }
    match action {
        ConflictAction::DoNothing => sql.push_str(" DO NOTHING"),
        ConflictAction::DoUpdate(assignments) => {
            if assignments.is_empty() {
                return Err(Error::invalid_query("upsert update has no fields to set"));
            }
            sql.push_str(" DO UPDATE SET ");
            write_assignments(dialect, &mut sql, &mut params, table, assignments)?;
        }
    }
    sql.push_str(" RETURNING ");
    sql.push_str(&column_list(table)?);
    Ok((sql, params))
}

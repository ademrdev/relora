//! Internal statement builders shared by the query builder, Active
//! Record, and bulk layers.
//!
//! Unlike [`crate::sql`], which exposes the simple public builders,
//! these helpers support expression assignments (`NOW()`,
//! `version = version + 1`, `EXCLUDED.col`), row locking, multi-row
//! inserts, and upserts. All values are bound as `$n` parameters;
//! identifiers are validated against model metadata and quoted.

use std::fmt::Write as _;

use crate::condition::{Condition, Order};
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::meta::TableMeta;
use crate::model::Model;
use crate::sql::{column_list, quote_ident};
use crate::value::Value;

/// One `SET` assignment in an `UPDATE` / `DO UPDATE`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Assignment {
    /// `"col" = $n` with a bound value (possibly NULL).
    Param(&'static str, Value),
    /// `"col" = NOW()` (database clock; no parameter).
    Now(&'static str),
    /// `"col" = "col" + 1` (optimistic-lock version bump).
    Increment(&'static str),
    /// `"col" = EXCLUDED."col"` (upsert proposed row).
    Excluded(&'static str),
    /// `"col" = NULL`.
    Null(&'static str),
    /// `"col" = "table"."col"` (assign the stored value back;
    /// used to keep an upsert's `DO UPDATE` valid when there is
    /// nothing to change and the conflict value is not known
    /// client-side, e.g. a generated primary key).
    SelfAssign(&'static str),
}

impl Assignment {
    /// The assigned column name.
    pub(crate) const fn column(&self) -> &'static str {
        match self {
            Self::Param(name, _)
            | Self::Now(name)
            | Self::Increment(name)
            | Self::Excluded(name)
            | Self::Null(name)
            | Self::SelfAssign(name) => name,
        }
    }
}

/// Row-locking clause for `SELECT`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Lock {
    /// `true` for `FOR UPDATE`, `false` for `FOR SHARE`.
    pub(crate) update: bool,
    /// Append `SKIP LOCKED`.
    pub(crate) skip_locked: bool,
    /// Append `NOWAIT`.
    pub(crate) no_wait: bool,
}

impl Lock {
    /// Renders the locking clause (without a leading space).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when both `SKIP LOCKED` and
    /// `NOWAIT` are set; Postgres accepts only one.
    pub(crate) fn to_sql(self) -> Result<String> {
        if self.skip_locked && self.no_wait {
            return Err(Error::invalid_query(
                "skip_locked and no_wait cannot be combined",
            ));
        }
        let mut sql = if self.update {
            "FOR UPDATE".to_owned()
        } else {
            "FOR SHARE".to_owned()
        };
        if self.skip_locked {
            sql.push_str(" SKIP LOCKED");
        }
        if self.no_wait {
            sql.push_str(" NOWAIT");
        }
        Ok(sql)
    }
}

/// Validates that `name` is a column of `table`.
pub(crate) fn check_column(table: &TableMeta, name: &str) -> Result<()> {
    if table.column(name).is_some() {
        Ok(())
    } else {
        Err(Error::invalid_query(format!(
            "column {name} does not belong to table {}",
            table.name
        )))
    }
}

/// Validates every column referenced by `conditions` and `order`
/// against the model metadata, so a condition built from another
/// model's column constants is rejected instead of silently
/// querying a same-named column.
pub(crate) fn validate_query_columns(
    table: &TableMeta,
    conditions: &[Condition],
    order: &[Order],
) -> Result<()> {
    for condition in conditions {
        validate_condition(table, condition)?;
    }
    for term in order {
        check_column(table, term.column)?;
    }
    Ok(())
}

/// Recursive column check for one condition tree.
fn validate_condition(table: &TableMeta, condition: &Condition) -> Result<()> {
    match condition {
        Condition::Comparison { column, .. }
        | Condition::IsNull { column, .. }
        | Condition::In { column, .. } => check_column(table, column),
        Condition::And(left, right) | Condition::Or(left, right) => {
            validate_condition(table, left)?;
            validate_condition(table, right)
        }
        Condition::Not(inner) => validate_condition(table, inner),
    }
}

/// The soft-delete auto-filter condition for the default
/// (exclude-trashed) mode, when the model has a soft-delete column.
pub(crate) fn not_trashed_condition(table: &TableMeta) -> Option<Condition> {
    table.soft_delete_column().map(|column| Condition::IsNull {
        column: column.name,
        negated: false,
    })
}

/// Managed-column bump assignments applied by every update path:
/// `updated_at = NOW()` and `version = version + 1`, for whichever
/// managed columns the model declares. `UpdateX` excludes managed
/// columns, so these always apply and cannot be overridden.
pub(crate) fn bump_assignments(table: &TableMeta) -> Vec<Assignment> {
    let mut assignments = Vec::new();
    if let Some(column) = table.updated_at_column() {
        assignments.push(Assignment::Now(column.name));
    }
    if let Some(column) = table.version_column() {
        assignments.push(Assignment::Increment(column.name));
    }
    assignments
}

/// Converts `(column, value)` pairs into parameter assignments.
pub(crate) fn param_assignments(values: Vec<(&'static str, Value)>) -> Vec<Assignment> {
    values
        .into_iter()
        .map(|(name, value)| Assignment::Param(name, value))
        .collect()
}

/// Options for [`select_locked_sql`].
pub(crate) struct SelectSpec<'a> {
    /// Filter conditions (already including soft-delete scope).
    pub(crate) conditions: &'a [Condition],
    /// Ordering terms.
    pub(crate) order: &'a [Order],
    /// Bound `LIMIT`, when set.
    pub(crate) limit: Option<u64>,
    /// Bound `OFFSET`, when set.
    pub(crate) offset: Option<u64>,
    /// Row-locking clause, when set.
    pub(crate) lock: Option<Lock>,
}

/// Builds a model `SELECT` with optional locking clause.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers, unknown
/// columns, an overflowing limit/offset, or conflicting lock flags.
pub(crate) fn select_locked_sql(
    table: &TableMeta,
    spec: &SelectSpec<'_>,
) -> Result<(String, Vec<Value>)> {
    validate_query_columns(table, spec.conditions, spec.order)?;
    let (mut sql, params) =
        crate::sql::select_sql(table, spec.conditions, spec.order, spec.limit, spec.offset)?;
    if let Some(lock) = spec.lock {
        sql.push(' ');
        sql.push_str(&lock.to_sql()?);
    }
    Ok((sql, params))
}

/// Builds `SELECT COUNT(*) FROM <table> WHERE <conditions>`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers or
/// unknown columns.
pub(crate) fn count_sql(
    table: &TableMeta,
    conditions: &[Condition],
) -> Result<(String, Vec<Value>)> {
    validate_query_columns(table, conditions, &[])?;
    let mut params = Vec::new();
    let mut sql = format!("SELECT COUNT(*) FROM {}", quote_ident(table.name)?);
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    Ok((sql, params))
}

/// Builds `SELECT 1 FROM <table> WHERE <conditions> LIMIT $n` for
/// existence checks.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers or
/// unknown columns.
pub(crate) fn exists_sql(
    table: &TableMeta,
    conditions: &[Condition],
) -> Result<(String, Vec<Value>)> {
    validate_query_columns(table, conditions, &[])?;
    let mut params = Vec::new();
    let mut sql = format!("SELECT 1 FROM {}", quote_ident(table.name)?);
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    params.push(Value::I64(1));
    let _ = write!(sql, " LIMIT ${}", params.len());
    Ok((sql, params))
}

/// Builds `UPDATE <table> SET <assignments> WHERE <conditions>`
/// with optional `RETURNING <all columns>`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when there is nothing to set,
/// for duplicate or unknown assignment columns, or for invalid
/// identifiers.
pub(crate) fn update_assignments_sql(
    table: &TableMeta,
    assignments: &[Assignment],
    conditions: &[Condition],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    if assignments.is_empty() {
        return Err(Error::invalid_query("update has no fields to set"));
    }
    validate_query_columns(table, conditions, &[])?;
    let mut params: Vec<Value> = Vec::new();
    let mut sql = format!("UPDATE {} SET ", quote_ident(table.name)?);
    write_assignments(&mut sql, &mut params, table, assignments)?;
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

/// Renders a comma-separated assignment list, appending bound
/// parameters in order. Rejects duplicate and unknown columns.
fn write_assignments(
    sql: &mut String,
    params: &mut Vec<Value>,
    table: &TableMeta,
    assignments: &[Assignment],
) -> Result<()> {
    for (i, assignment) in assignments.iter().enumerate() {
        let name = assignment.column();
        check_column(table, name)?;
        if assignments[..i].iter().any(|seen| seen.column() == name) {
            return Err(Error::invalid_query(format!(
                "duplicate column {name} in assignment list"
            )));
        }
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&quote_ident(name)?);
        match assignment {
            Assignment::Param(_, value) => {
                params.push(value.clone());
                let _ = write!(sql, " = ${}", params.len());
            }
            Assignment::Now(_) => sql.push_str(" = NOW()"),
            Assignment::Increment(_) => {
                // Qualify the RHS with the table name: in an
                // upsert's DO UPDATE, a bare column reference is
                // ambiguous between the target row and EXCLUDED.
                let _ = write!(
                    sql,
                    " = {}.{} + 1",
                    quote_ident(table.name)?,
                    quote_ident(name)?
                );
            }
            Assignment::Excluded(_) => {
                let _ = write!(sql, " = EXCLUDED.{}", quote_ident(name)?);
            }
            Assignment::Null(_) => sql.push_str(" = NULL"),
            Assignment::SelfAssign(_) => {
                let _ = write!(
                    sql,
                    " = {}.{}",
                    quote_ident(table.name)?,
                    quote_ident(name)?
                );
            }
        }
    }
    Ok(())
}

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
                    let _ = write!(sql, "${}", params.len());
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
    table: &TableMeta,
    values: &[(&'static str, Value)],
    conflict_column: &'static str,
    action: &ConflictAction,
) -> Result<(String, Vec<Value>)> {
    check_column(table, conflict_column)?;
    let (mut sql, mut params) = crate::sql::insert_sql(table, values, false)?;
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
            write_assignments(&mut sql, &mut params, table, assignments)?;
        }
    }
    sql.push_str(" RETURNING ");
    sql.push_str(&column_list(table)?);
    Ok((sql, params))
}

/// Renders a caller-supplied primary-key value for
/// [`crate::Error::Conflict`]. Only scalar identifiers are rendered;
/// anything else becomes a placeholder so data never leaks. A
/// `sensitive` primary key is always redacted.
pub(crate) fn pk_display(value: &Value, sensitive: bool) -> String {
    if sensitive {
        return "<redacted>".to_owned();
    }
    match value {
        Value::Bool(v) => v.to_string(),
        Value::I16(v) => v.to_string(),
        Value::I32(v) => v.to_string(),
        Value::I64(v) => v.to_string(),
        Value::Text(v) => v.clone(),
        Value::Uuid(v) => v.to_string(),
        _ => "<pk>".to_owned(),
    }
}

#[cfg(test)]
mod tests;

/// Builds the [`Error::Conflict`] for a write that matched no
/// row, redacting a sensitive identifier.
pub(crate) fn conflict_error<M: Model>(id: &Value, sensitive: bool) -> Error {
    Error::Conflict {
        table: M::TABLE.name.to_owned(),
        id: pk_display(id, sensitive),
    }
}

/// Existence check for writes with nothing to set (for example
/// `save()` on a primary-key-only model whose key is generated,
/// where self-assigning the key is rejected by Postgres):
/// `SELECT <columns> FROM <table> WHERE <conditions> LIMIT $n
/// FOR UPDATE`, returning the stored row. The conditions carry
/// the primary-key / conflict-column match plus any soft-delete
/// and version guards, so a missing, trashed, or stale-version
/// row is [`Error::Conflict`] exactly as an `UPDATE` matching no
/// row would be. `FOR UPDATE` holds the row lock for the rest of
/// the caller's transaction (outside one it is released at
/// statement end, like the update it replaces).
///
/// # Errors
///
/// Returns [`Error::Conflict`] when no row matches, or a
/// database/decode error.
pub(crate) async fn fetch_locked_existing<M: Model>(
    executor: &impl Executor,
    conditions: &[Condition],
    conflict_id: &Value,
    conflict_sensitive: bool,
) -> Result<M> {
    match fetch_locked_optional::<M>(executor, conditions).await? {
        Some(model) => Ok(model),
        None => Err(conflict_error::<M>(conflict_id, conflict_sensitive)),
    }
}

/// [`fetch_locked_existing`] without the conflict mapping:
/// `SELECT ... FOR UPDATE` returning `None` when no row matches.
pub(crate) async fn fetch_locked_optional<M: Model>(
    executor: &impl Executor,
    conditions: &[Condition],
) -> Result<Option<M>> {
    let (sql, params) = select_locked_sql(
        &M::TABLE,
        &SelectSpec {
            conditions,
            order: &[],
            limit: Some(2),
            offset: None,
            lock: Some(Lock {
                update: true,
                skip_locked: false,
                no_wait: false,
            }),
        },
    )?;
    executor
        .fetch_optional_model::<M>(crate::sql::Sql::from_generated(&sql), params)
        .await
}

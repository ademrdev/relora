//! Internal statement builders shared by the query builder, Active
//! Record, and bulk layers.
//!
//! Unlike [`crate::sql`], which exposes the simple public builders,
//! these helpers support expression assignments (`NOW()` on
//! Postgres, a bound client timestamp on SQLite,
//! `version = version + 1`, `EXCLUDED.col`), row locking
//! (Postgres only), multi-row inserts, and upserts. All values
//! are bound parameters in the executor's [`Dialect`];
//! identifiers are validated against model metadata and quoted.

use std::fmt::Write as _;

use crate::condition::{Condition, Order};
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::meta::TableMeta;
use crate::model::Model;
use crate::sql::{column_list, quote_ident};
use crate::value::Value;

mod insert;

pub(crate) use insert::{ConflictAction, insert_many_sql, upsert_sql};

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
    /// Who asked for the lock; see [`LockOrigin`].
    pub(crate) origin: LockOrigin,
}

/// Origin of a [`Lock`]. An internal existence-check lock
/// (Active Record save/upsert fallback) renders as nothing on
/// dialects without row locking — the check is still correct
/// under SQLite's database write lock / statement atomicity —
/// while a user-requested lock is an explicit error there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LockOrigin {
    /// Requested through the query builder (`for_update` etc.).
    User,
    /// Relora-internal existence check.
    Internal,
}

impl Lock {
    /// Renders the locking clause (without a leading space).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when both `SKIP LOCKED` and
    /// `NOWAIT` are set; Postgres accepts only one.
    /// Renders the locking clause for `dialect` (empty string for
    /// an internal lock on a dialect without row locking).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for conflicting flags, or
    /// for a user-requested lock on SQLite, which has no row
    /// locking: silently dropping `for_update` would break the
    /// caller's concurrency assumptions, so it fails loudly.
    /// Use a `BEGIN IMMEDIATE` transaction
    /// (`TxMode::Immediate`) for write exclusion there.
    pub(crate) fn to_sql_for(self, dialect: Dialect) -> Result<String> {
        if dialect == Dialect::Sqlite {
            if self.origin == LockOrigin::Internal {
                return Ok(String::new());
            }
            return Err(Error::invalid_query(
                "row locking (for_update/for_share/skip_locked/no_wait) is not supported on sqlite:                  sqlite locks the whole database for writers; use an immediate transaction instead",
            ));
        }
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
    dialect: Dialect,
    table: &TableMeta,
    spec: &SelectSpec<'_>,
) -> Result<(String, Vec<Value>)> {
    validate_query_columns(table, spec.conditions, spec.order)?;
    let (mut sql, params) = crate::sql::select_sql_for(
        dialect,
        table,
        spec.conditions,
        spec.order,
        spec.limit,
        spec.offset,
    )?;
    if let Some(lock) = spec.lock {
        let clause = lock.to_sql_for(dialect)?;
        if !clause.is_empty() {
            sql.push(' ');
            sql.push_str(&clause);
        }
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
    dialect: Dialect,
    table: &TableMeta,
    conditions: &[Condition],
) -> Result<(String, Vec<Value>)> {
    validate_query_columns(table, conditions, &[])?;
    let mut params = Vec::new();
    let mut sql = format!("SELECT COUNT(*) FROM {}", quote_ident(table.name)?);
    let filters = Condition::write_all_for(dialect, conditions, &mut params)?;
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
    dialect: Dialect,
    table: &TableMeta,
    conditions: &[Condition],
) -> Result<(String, Vec<Value>)> {
    validate_query_columns(table, conditions, &[])?;
    let mut params = Vec::new();
    let mut sql = format!("SELECT 1 FROM {}", quote_ident(table.name)?);
    let filters = Condition::write_all_for(dialect, conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    params.push(Value::I64(1));
    sql.push_str(" LIMIT ");
    dialect.write_placeholder(&mut sql, params.len());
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
    dialect: Dialect,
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
    write_assignments(dialect, &mut sql, &mut params, table, assignments)?;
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

/// Renders a comma-separated assignment list, appending bound
/// parameters in order. Rejects duplicate and unknown columns.
pub(super) fn write_assignments(
    dialect: Dialect,
    sql: &mut String,
    params: &mut Vec<Value>,
    table: &TableMeta,
    assignments: &[Assignment],
) -> Result<()> {
    // One client timestamp per statement on SQLite (no NOW()):
    // every managed bump in the statement stamps the same
    // instant, like Postgres' transaction_timestamp NOW().
    let mut now: Option<Value> = None;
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
                sql.push_str(" = ");
                dialect.write_placeholder(sql, params.len());
            }
            Assignment::Now(_) => match dialect {
                Dialect::Postgres => sql.push_str(" = NOW()"),
                Dialect::Sqlite => {
                    let stamp = now.get_or_insert_with(|| Value::Timestamp(jiff::Timestamp::now()));
                    params.push(stamp.clone());
                    sql.push_str(" = ");
                    dialect.write_placeholder(sql, params.len());
                }
            },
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
        executor.dialect(),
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
                origin: LockOrigin::Internal,
            }),
        },
    )?;
    executor
        .fetch_optional_model::<M>(crate::sql::Sql::from_generated(&sql), params)
        .await
}

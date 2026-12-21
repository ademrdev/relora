//! Bulk inserts and upserts (task 2.6).
//!
//! [`ActiveRecord::insert_many`](crate::ActiveRecord::insert_many)
//! inserts many rows with chunked multi-row `INSERT ... RETURNING`
//! statements. [`Upsert`] is the builder returned by
//! [`ActiveRecord::insert_on_conflict`](crate::ActiveRecord::insert_on_conflict).

use std::marker::PhantomData;

use crate::condition::{Condition, Op};
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::Model;
use crate::statement::{
    Assignment, ConflictAction, bump_assignments, check_column, conflict_error,
    fetch_locked_optional, not_trashed_condition, param_assignments, upsert_sql,
};
use crate::value::Value;

/// Maximum rows per multi-row `INSERT` statement.
const MAX_ROWS_PER_STATEMENT: usize = 1000;
/// Bound-parameter budget per statement on Postgres (shared
/// with `IN` lists; safely under its 65,535 parameter limit).
/// SQLite's budget is lower; see [`Dialect::max_params`].
const MAX_PARAMS_PER_STATEMENT: usize = crate::condition::MAX_IN_PARAMS;

/// Implementation of `insert_many`: chunked multi-row inserts,
/// executed as one atomic batch.
///
/// Chunk size is at most 1,000 rows and additionally capped so a
/// statement binds at most the dialect's parameter budget (wide
/// models chunk smaller). Rows may omit different defaulted
/// columns; on Postgres omitted cells use the `DEFAULT` keyword,
/// on SQLite (which has no `DEFAULT` inside `VALUES`) consecutive
/// rows with the same column set form one statement each. An
/// empty input runs no query.
///
/// All statements are generated up front and run through
/// [`Executor::fetch_rows_atomic`], so on first-party backends
/// the whole call is all-or-nothing even outside an explicit
/// transaction: a constraint failure in a later chunk or
/// column-set run rolls back every earlier statement of the
/// call. Decoding the `RETURNING` rows and checking that
/// exactly one row came back per supplied row also happen
/// inside the atomic boundary, so a decode failure or a
/// trigger silently skipping a row (`RAISE(IGNORE)` /
/// `RETURN NULL`) errors and rolls back instead of leaving
/// rows behind or returning a short vector. (Inside a
/// transaction the batch is a savepoint, so the outer
/// transaction stays usable after the error.) A custom
/// executor that does not override the atomic hook gets the
/// sequential, non-atomic default.
pub(crate) async fn insert_many_impl<M: Model>(
    executor: &impl Executor,
    rows: Vec<M::New>,
) -> Result<Vec<M>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let value_rows: Vec<Vec<(&'static str, Value)>> = rows.iter().map(M::new_values).collect();
    let dialect = executor.dialect();
    if dialect == Dialect::Sqlite {
        // SQLite stores NaN as NULL, which would silently write
        // NULL (or fail a NOT NULL constraint) instead of the
        // value supplied. Reject before any statement runs; the
        // SQLite binder rejects NaN too, for single-row paths.
        for row in &value_rows {
            for (_, value) in row {
                if matches!(value, Value::F32(v) if v.is_nan())
                    || matches!(value, Value::F64(v) if v.is_nan())
                {
                    return Err(Error::Encode {
                        message: "NaN cannot be stored on sqlite (it would become NULL)".to_owned(),
                    });
                }
            }
        }
    }
    let max_params = match dialect {
        Dialect::Postgres => MAX_PARAMS_PER_STATEMENT,
        Dialect::Sqlite => dialect.max_params(),
    };
    let widest = value_rows.iter().map(Vec::len).max().unwrap_or(0);
    let chunk_size = max_params
        .checked_div(widest)
        .map_or(MAX_ROWS_PER_STATEMENT, |per_statement| {
            MAX_ROWS_PER_STATEMENT.min(per_statement.max(1))
        });
    // Generate every statement before executing any, so a
    // generation error cannot leave earlier chunks inserted.
    let mut statements: Vec<(crate::sql::OwnedSql, Vec<Value>)> = Vec::new();
    for chunk in value_rows.chunks(chunk_size) {
        if chunk.iter().all(Vec::is_empty) {
            // Every column is generated/managed/defaulted:
            // DEFAULT VALUES inserts one row at a time.
            for _ in chunk {
                let (sql, params) = crate::sql::insert_sql_for(dialect, &M::TABLE, &[], true)?;
                statements.push((crate::sql::OwnedSql::from_generated(sql), params));
            }
        } else if dialect == Dialect::Sqlite {
            // SQLite has no DEFAULT keyword inside VALUES, so
            // rows omitting different defaulted columns cannot
            // share one statement. Insert consecutive runs with
            // the same column set together (preserving order);
            // each run's omitted columns take their defaults.
            // The runs still commit or roll back together via
            // the atomic batch below.
            let mut start = 0;
            while start < chunk.len() {
                let mut end = start + 1;
                while end < chunk.len() && same_columns(&chunk[start], &chunk[end]) {
                    end += 1;
                }
                let (sql, params) =
                    crate::statement::insert_many_sql(dialect, &M::TABLE, &chunk[start..end])?;
                statements.push((crate::sql::OwnedSql::from_generated(sql), params));
                start = end;
            }
        } else {
            let (sql, params) = crate::statement::insert_many_sql(dialect, &M::TABLE, chunk)?;
            statements.push((crate::sql::OwnedSql::from_generated(sql), params));
        }
    }
    let expected = value_rows.len();
    let mut inserted: Vec<M> = Vec::with_capacity(expected);
    executor
        .fetch_rows_atomic(statements, |batches| {
            // Inside the atomic boundary: count and decode
            // validation errors roll the batch back.
            let returned: usize = batches.iter().map(Vec::len).sum();
            if returned != expected {
                return Err(Error::decode(
                    M::TABLE.name,
                    format!(
                        "insert_many expected {expected} RETURNING rows, found {returned}                          (a trigger may have skipped a row)"
                    ),
                ));
            }
            for batch in batches {
                for row in batch {
                    let raw: Vec<Value> =
                        row.columns().iter().map(|(_, value)| value.clone()).collect();
                    crate::model::check_value_count(&M::TABLE, &raw)?;
                    let values = raw
                        .into_iter()
                        .zip(M::TABLE.columns.iter())
                        .map(|(value, column)| dialect.coerce_decoded(column, value))
                        .collect::<Result<Vec<_>>>()?;
                    inserted.push(M::from_values(values)?);
                }
            }
            Ok(())
        })
        .await?;
    Ok(inserted)
}

/// Whether two insert rows supply the same columns (order may
/// differ; the statement's column list is metadata-ordered).
fn same_columns(left: &[(&'static str, Value)], right: &[(&'static str, Value)]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .all(|(name, _)| right.iter().any(|(other, _)| other == name))
}

/// Builder for `INSERT ... ON CONFLICT`, returned by
/// [`ActiveRecord::insert_on_conflict`](crate::ActiveRecord::insert_on_conflict).
///
/// Finish with exactly one terminal: [`Upsert::do_nothing`],
/// [`Upsert::do_update`], or [`Upsert::do_update_excluded`].
///
/// For soft-deletable models the conflict target carries the
/// partial-index predicate `WHERE "deleted_at" IS NULL`, so a
/// trashed row never blocks re-inserting the same unique value.
/// The schema must have a matching partial unique index, e.g.
/// `CREATE UNIQUE INDEX ON users (email) WHERE deleted_at IS NULL`;
/// a plain unique constraint will not match and Postgres will
/// reject the statement.
pub struct Upsert<'a, M: Model, E> {
    executor: &'a E,
    new: M::New,
    conflict_column: &'static str,
    marker: PhantomData<fn() -> M>,
}

impl<M: Model, E> std::fmt::Debug for Upsert<'_, M, E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Upsert")
            .field("table", &M::TABLE.name)
            .field("conflict_column", &self.conflict_column)
            .finish()
    }
}

impl<'a, M: Model, E: Executor> Upsert<'a, M, E> {
    /// Creates an upsert builder. Used by the `ActiveRecord`
    /// default method; prefer
    /// `User::insert_on_conflict(&db, new, User::EMAIL)`.
    pub(crate) fn new(executor: &'a E, new: M::New, conflict_column: &'static str) -> Self {
        Self {
            executor,
            new,
            conflict_column,
            marker: PhantomData,
        }
    }

    /// `ON CONFLICT DO NOTHING`: inserts, or returns `None` when
    /// a conflicting (non-trashed) row already exists.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] when the conflict
    /// column does not belong to the model, or a database error.
    pub async fn do_nothing(self) -> Result<Option<M>> {
        let values = M::new_values(&self.new);
        let (sql, params) = upsert_sql(
            self.executor.dialect(),
            &M::TABLE,
            &values,
            self.conflict_column,
            &ConflictAction::DoNothing,
        )?;
        self.executor
            .fetch_optional_model(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// `ON CONFLICT DO UPDATE` with the given partial update:
    /// inserts, or updates the conflicting row and returns it.
    /// `updated_at`/`version` bumps always apply on the update
    /// path. When there is nothing to set (empty update and no
    /// managed bumps), the existing row is returned unchanged
    /// via an existence check instead of a self-assignment
    /// (which Postgres rejects for generated columns).
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] when the conflict
    /// column is unknown, or a database error.
    pub async fn do_update(self, update: M::Update) -> Result<M> {
        let mut assignments = param_assignments(M::update_values(&update));
        assignments.extend(bump_assignments(&M::TABLE));
        if assignments.is_empty() {
            return self.do_nothing_to_set().await;
        }
        self.do_update_assignments(assignments).await
    }

    /// `ON CONFLICT DO UPDATE` setting every inserted column
    /// (except the conflict target and primary key) from
    /// `EXCLUDED`, i.e. the proposed row wins. Columns omitted
    /// from `NewX` (database defaults) are left unchanged on the
    /// update path. `updated_at`/`version` bumps always apply.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] when the conflict
    /// column is unknown, or a database error.
    pub async fn do_update_excluded(self) -> Result<M> {
        let values = M::new_values(&self.new);
        let pk_name = M::TABLE.primary_key().map(|column| column.name);
        let mut assignments: Vec<Assignment> = values
            .iter()
            .map(|(name, _)| *name)
            .filter(|name| *name != self.conflict_column && Some(*name) != pk_name)
            .map(Assignment::Excluded)
            .collect();
        assignments.extend(bump_assignments(&M::TABLE));
        if assignments.is_empty() {
            // Only the conflict column was proposed and there are
            // no managed bumps: return the existing row unchanged
            // via an existence check. Self-assigning the conflict
            // column from EXCLUDED would be rejected by Postgres
            // when that column is generated.
            return self.do_nothing_to_set().await;
        }
        self.do_update_assignments(assignments).await
    }

    /// Upsert with nothing to set on the update path: insert, or
    /// return the conflicting row unchanged.
    ///
    /// When the proposed conflict value is known client-side,
    /// this is `DO NOTHING` plus a `SELECT ... FOR UPDATE` of
    /// the existing row (not-trashed guard included), retried a
    /// few times if the row is deleted/trashed between the two
    /// statements. When the conflict value is database-generated
    /// or defaulted (absent from `NewX`, e.g. a generated primary
    /// key), the existing row cannot be identified client-side,
    /// so a single statement self-assigns some non-generated
    /// column from the stored row (`SET col = table.col`), which
    /// keeps `DO UPDATE` valid and returns the row unchanged.
    /// A model with no non-generated column at all (primary-key-
    /// only with a generated key) cannot do either and is
    /// [`Error::InvalidQuery`]; use
    /// [`do_nothing`](Upsert::do_nothing) there.
    async fn do_nothing_to_set(self) -> Result<M> {
        check_column(&M::TABLE, self.conflict_column)?;
        let values = M::new_values(&self.new);
        let conflict_value = values
            .iter()
            .find(|(name, value)| *name == self.conflict_column && !value.is_null())
            .map(|(_, value)| value.clone());
        let Some(conflict_value) = conflict_value else {
            let candidate = M::TABLE
                .columns
                .iter()
                .find(|column| !column.generated())
                .map(|column| column.name);
            return match candidate {
                Some(name) => {
                    self.do_update_assignments(vec![Assignment::SelfAssign(name)])
                        .await
                }
                None => Err(Error::invalid_query(
                    "upsert has nothing to set and every column is generated, \
                     so the conflicting row cannot be returned unchanged; \
                     use do_nothing() instead",
                )),
            };
        };
        let sensitive = M::TABLE
            .column(self.conflict_column)
            .is_some_and(crate::meta::ColumnMeta::sensitive);
        for _ in 0..3 {
            let (sql, params) = upsert_sql(
                self.executor.dialect(),
                &M::TABLE,
                &values,
                self.conflict_column,
                &ConflictAction::DoNothing,
            )?;
            if let Some(inserted) = self
                .executor
                .fetch_optional_model::<M>(crate::sql::Sql::from_generated(&sql), params)
                .await?
            {
                return Ok(inserted);
            }
            let mut conditions = vec![Condition::Comparison {
                column: self.conflict_column,
                op: Op::Eq,
                value: conflict_value.clone(),
            }];
            if let Some(condition) = not_trashed_condition(&M::TABLE) {
                conditions.push(condition);
            }
            if let Some(existing) = fetch_locked_optional::<M>(self.executor, &conditions).await? {
                return Ok(existing);
            }
            // The conflicting row was deleted or trashed between
            // the insert attempt and the select; retry the insert.
        }
        Err(conflict_error::<M>(&conflict_value, sensitive))
    }

    /// Shared `DO UPDATE` execution returning the stored row.
    async fn do_update_assignments(self, assignments: Vec<Assignment>) -> Result<M> {
        let values = M::new_values(&self.new);
        let (sql, params) = upsert_sql(
            self.executor.dialect(),
            &M::TABLE,
            &values,
            self.conflict_column,
            &ConflictAction::DoUpdate(assignments),
        )?;
        self.executor
            .fetch_one_model(crate::sql::Sql::from_generated(&sql), params)
            .await
    }
}

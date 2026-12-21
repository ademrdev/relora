//! Active Record convenience CRUD: [`ActiveRecord`].
//!
//! A blanket-implemented extension trait over every [`Model`], so
//! `User::insert(&db, new)` works once the trait is in scope
//! (`use relora::ActiveRecord;`). The derive also generates
//! inherent forwarding methods, so the trait import is optional
//! for concrete models; the trait is what generic code bounds on.
//!
//! Semantics shared by all write paths:
//!
//! - Managed columns are excluded from `NewX`/`UpdateX`, so
//!   inserts rely on database defaults for `created_at`,
//!   `updated_at`, `version`, and `deleted_at` (declare
//!   `DEFAULT NOW()` / `DEFAULT 1` in the schema).
//! - Every update bumps `updated_at = NOW()` (database clock, not
//!   a bound parameter) and `version = version + 1` when declared.
//!   There is no way to set them explicitly through `UpdateX`.
//! - Soft-deleted rows are invisible to reads and updates by
//!   default, exactly as in the query builder.
//! - Writes that match no row (missing, trashed, or a stale
//!   version) return [`Error::Conflict`] carrying the table and
//!   the caller-supplied primary key.

use std::future::Future;

use crate::bulk::{Upsert, insert_many_impl};
use crate::condition::{Condition, Op};
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::{Column, Model};
use crate::query::Query;
use crate::statement::{
    Assignment, bump_assignments, conflict_error, fetch_locked_existing, not_trashed_condition,
    param_assignments, update_assignments_sql, validate_query_columns,
};
use crate::value::{IntoValue, Value};

/// Active Record operations for a model. Blanket-implemented for
/// every `M: Model`; do not implement manually.
pub trait ActiveRecord: Model {
    /// Inserts `new` and returns the stored row (`RETURNING` all
    /// columns, so generated keys, defaults, and timestamps are
    /// populated).
    ///
    /// # Errors
    ///
    /// Returns a database error, e.g.
    /// [`Error::Constraint`] on a unique violation.
    fn insert<'a, E: Executor>(
        executor: &'a E,
        new: Self::New,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
        Self::New: Send + 'a,
    {
        async move {
            let values = Self::new_values(&new);
            let (sql, params) =
                crate::sql::insert_sql_for(executor.dialect(), &Self::TABLE, &values, true)?;
            executor
                .fetch_one_model(crate::sql::Sql::from_generated(&sql), params)
                .await
        }
    }

    /// Inserts many rows with chunked multi-row
    /// `INSERT ... RETURNING` statements (at most 1,000 rows and
    /// the dialect's bound-parameter budget per statement) and
    /// returns the stored rows. An empty input runs no query and
    /// returns an empty vector. The whole call is atomic on
    /// first-party backends — chunks (and, on SQLite, runs of
    /// rows omitting different defaulted columns) commit or roll
    /// back together, even outside an explicit transaction;
    /// inside one, the batch is a savepoint. Row order in the
    /// result follows insertion order in practice, but SQL does
    /// not guarantee `RETURNING` order.
    ///
    /// # Errors
    ///
    /// Returns a database error on the first failing statement;
    /// no row from this call remains inserted (a custom executor
    /// that does not override
    /// `Executor::fetch_rows_atomic`
    /// keeps the sequential, non-atomic default).
    fn insert_many<'a, E: Executor>(
        executor: &'a E,
        rows: Vec<Self::New>,
    ) -> impl Future<Output = Result<Vec<Self>>> + Send + 'a
    where
        Self: 'a,
        Self::New: Send + 'a,
    {
        insert_many_impl::<Self>(executor, rows)
    }

    /// Starts an upsert: `INSERT ... ON CONFLICT (<column>)`.
    /// Finish with `do_nothing()`, `do_update(update)`, or
    /// `do_update_excluded()` on the returned [`Upsert`] builder.
    /// The conflict column must have a unique index (partial,
    /// `WHERE deleted_at IS NULL`, for soft-deletable models).
    fn insert_on_conflict<E: Executor, T>(
        executor: &E,
        new: Self::New,
        column: Column<Self, T>,
    ) -> Upsert<'_, Self, E> {
        Upsert::new(executor, new, column.name())
    }

    /// Finds a row by primary key, or `None`. Soft-deleted rows
    /// are not found.
    ///
    /// # Errors
    ///
    /// Returns a database error.
    fn find<'a, E: Executor>(
        executor: &'a E,
        pk: Self::Pk,
    ) -> impl Future<Output = Result<Option<Self>>> + Send + 'a
    where
        Self: 'a,
        Self::Pk: IntoValue + Send + 'a,
    {
        async move {
            Query::<Self>::new()
                .filter(pk_condition::<Self>(pk.into_value())?)
                .fetch_optional(executor)
                .await
        }
    }

    /// Finds a row by primary key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no (non-trashed) row
    /// matches, or a database error.
    fn find_or_fail<'a, E: Executor>(
        executor: &'a E,
        pk: Self::Pk,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
        Self::Pk: IntoValue + Send + 'a,
    {
        async move {
            Query::<Self>::new()
                .filter(pk_condition::<Self>(pk.into_value())?)
                .fetch_one(executor)
                .await
        }
    }

    /// Applies a partial update to the row with primary key `pk`
    /// and returns the stored row. `updated_at`/`version` bumps
    /// always apply; the version is incremented unconditionally
    /// (use [`ActiveRecord::save`] for an optimistic-lock check
    /// against a known version).
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the row is missing or
    /// soft-deleted, [`Error::InvalidQuery`] when there is
    /// nothing to set, or a database error.
    fn update<'a, E: Executor>(
        executor: &'a E,
        pk: Self::Pk,
        update: Self::Update,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
        Self::Pk: IntoValue + Send + 'a,
        Self::Update: Send + 'a,
    {
        async move {
            let pk_value = pk.into_value();
            let mut assignments = param_assignments(Self::update_values(&update));
            assignments.extend(bump_assignments(&Self::TABLE));
            let mut conditions = vec![pk_condition::<Self>(pk_value.clone())?];
            if let Some(condition) = not_trashed_condition(&Self::TABLE) {
                conditions.push(condition);
            }
            let (sql, params) = update_assignments_sql(
                executor.dialect(),
                &Self::TABLE,
                &assignments,
                &conditions,
                true,
            )?;
            fetch_returning_or_conflict::<Self>(executor, &sql, params, &pk_value).await
        }
    }

    /// Saves this instance: writes every column (except the
    /// primary key, generated columns, and the managed
    /// `created_at`/`deleted_at`) from `self`, bumps
    /// `updated_at` to `NOW()` and increments `version`, and
    /// returns the stored row.
    ///
    /// `created_at` and `deleted_at` are never written from
    /// `self`, and soft-deleted rows never match: saving a
    /// trashed (or since-trashed) instance is a
    /// [`Error::Conflict`], never a resurrection. Use
    /// [`ActiveRecord::restore`] to un-trash a row.
    ///
    /// When the model has a version column, the update only
    /// applies if the stored version still equals `self`'s —
    /// the optimistic-lock check. When there is nothing to set
    /// (a primary-key-only model, for example), `save` verifies
    /// the row exists (and is not trashed / stale) with a
    /// `SELECT ... FOR UPDATE` instead of self-assigning a
    /// possibly generated key.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when no row matched (stale
    /// version, or the row is missing or soft-deleted), or a
    /// database error.
    fn save<'a, E: Executor>(
        &'a self,
        executor: &'a E,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
    {
        async move {
            let values = self.values();
            let mut assignments: Vec<Assignment> = Vec::new();
            let mut conditions = vec![pk_condition::<Self>(self.pk_value())?];
            for (column, value) in Self::TABLE.columns.iter().zip(values) {
                if column.primary_key() {
                    continue;
                }
                if column.version() {
                    conditions.push(Condition::Comparison {
                        column: column.name,
                        op: Op::Eq,
                        value,
                    });
                    assignments.push(Assignment::Increment(column.name));
                } else if column.updated_at() {
                    assignments.push(Assignment::Now(column.name));
                } else if column.created_at() || column.soft_delete() {
                    // Managed lifecycle columns are never written
                    // from self: created_at is immutable and
                    // deleted_at changes only via delete/restore.
                } else if !column.generated() {
                    assignments.push(Assignment::Param(column.name, value));
                }
            }
            if let Some(condition) = not_trashed_condition(&Self::TABLE) {
                conditions.push(condition);
            }
            if assignments.is_empty() {
                // Nothing to set (e.g. a primary-key-only model,
                // possibly with only created_at/soft-delete
                // columns): self-assigning the key is not an
                // option when it is generated (Postgres rejects
                // updating a GENERATED ALWAYS identity/generated
                // column), so verify existence instead. The
                // conditions still carry the pk, version, and
                // not-trashed guards, so missing/trashed/stale
                // rows conflict exactly as an UPDATE would.
                // (With only version/updated_at bumps to apply,
                // assignments is non-empty and the UPDATE below
                // runs with the bump alone.)
                return fetch_locked_existing::<Self>(
                    executor,
                    &conditions,
                    &self.pk_value(),
                    Self::TABLE
                        .primary_key()
                        .is_some_and(crate::meta::ColumnMeta::sensitive),
                )
                .await;
            }
            let (sql, params) = update_assignments_sql(
                executor.dialect(),
                &Self::TABLE,
                &assignments,
                &conditions,
                true,
            )?;
            fetch_returning_or_conflict::<Self>(executor, &sql, params, &self.pk_value()).await
        }
    }

    /// Deletes the row with primary key `pk` and returns it as
    /// stored after the delete. Soft-deletable models stamp
    /// `deleted_at = NOW()` (plus bumps); other models hard-delete.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the row is missing or
    /// already trashed, or a database error.
    fn delete_by_id<'a, E: Executor>(
        executor: &'a E,
        pk: Self::Pk,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
        Self::Pk: IntoValue + Send + 'a,
    {
        async move { delete_impl::<Self>(executor, pk.into_value(), false).await }
    }

    /// Deletes this instance's row; see
    /// [`ActiveRecord::delete_by_id`]. `self` is not mutated; the
    /// returned row carries the stamped `deleted_at`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the row is missing or
    /// already trashed, or a database error.
    fn delete<'a, E: Executor>(
        &'a self,
        executor: &'a E,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
    {
        async move { delete_impl::<Self>(executor, self.pk_value(), false).await }
    }

    /// Hard-deletes the row with primary key `pk` whatever its
    /// trashed state, returning the deleted row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the row does not exist,
    /// or a database error.
    fn force_delete_by_id<'a, E: Executor>(
        executor: &'a E,
        pk: Self::Pk,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
        Self::Pk: IntoValue + Send + 'a,
    {
        async move { delete_impl::<Self>(executor, pk.into_value(), true).await }
    }

    /// Hard-deletes this instance's row; see
    /// [`ActiveRecord::force_delete_by_id`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::Conflict`] when the row does not exist,
    /// or a database error.
    fn force_delete<'a, E: Executor>(
        &'a self,
        executor: &'a E,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
    {
        async move { delete_impl::<Self>(executor, self.pk_value(), true).await }
    }

    /// Restores the soft-deleted row with primary key `pk`:
    /// clears `deleted_at`, bumps `updated_at`/`version`, and
    /// returns the stored row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when the model has no
    /// soft-delete column, [`Error::Conflict`] when the row is
    /// missing or not trashed, or a database error.
    fn restore_by_id<'a, E: Executor>(
        executor: &'a E,
        pk: Self::Pk,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
        Self::Pk: IntoValue + Send + 'a,
    {
        async move { restore_impl::<Self>(executor, pk.into_value()).await }
    }

    /// Restores this instance's row; see
    /// [`ActiveRecord::restore_by_id`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when the model has no
    /// soft-delete column, [`Error::Conflict`] when the row is
    /// missing or not trashed, or a database error.
    fn restore<'a, E: Executor>(
        &'a self,
        executor: &'a E,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
    {
        async move { restore_impl::<Self>(executor, self.pk_value()).await }
    }
}

impl<M: Model> ActiveRecord for M {}

/// `"pk" = $n` condition for a primary-key value.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when the metadata declares no
/// primary key (derived models always have one).
fn pk_condition<M: Model>(pk_value: Value) -> Result<Condition> {
    let pk = M::TABLE
        .primary_key()
        .ok_or_else(|| Error::invalid_query("model has no primary key"))?;
    Ok(Condition::Comparison {
        column: pk.name,
        op: Op::Eq,
        value: pk_value,
    })
}

/// Fetches a `RETURNING` row, mapping "no row" to
/// [`Error::Conflict`] for the given primary key.
async fn fetch_returning_or_conflict<M: Model>(
    executor: &impl Executor,
    sql: &str,
    params: Vec<Value>,
    pk_value: &Value,
) -> Result<M> {
    match executor
        .fetch_optional_model::<M>(crate::sql::Sql::from_generated(sql), params)
        .await?
    {
        Some(model) => Ok(model),
        None => Err(conflict_error::<M>(
            pk_value,
            M::TABLE
                .primary_key()
                .is_some_and(crate::meta::ColumnMeta::sensitive),
        )),
    }
}

/// Shared soft/hard delete by primary-key value.
async fn delete_impl<M: Model>(
    executor: &impl Executor,
    pk_value: Value,
    force: bool,
) -> Result<M> {
    let mut conditions = vec![pk_condition::<M>(pk_value.clone())?];
    if !force && let Some(column) = M::TABLE.soft_delete_column() {
        if let Some(condition) = not_trashed_condition(&M::TABLE) {
            conditions.push(condition);
        }
        let mut assignments = vec![Assignment::Now(column.name)];
        assignments.extend(bump_assignments(&M::TABLE));
        let (sql, params) = update_assignments_sql(
            executor.dialect(),
            &M::TABLE,
            &assignments,
            &conditions,
            true,
        )?;
        return fetch_returning_or_conflict::<M>(executor, &sql, params, &pk_value).await;
    }
    validate_query_columns(&M::TABLE, &conditions, &[])?;
    let (sql, params) =
        crate::sql::delete_sql_for(executor.dialect(), &M::TABLE, &conditions, true)?;
    fetch_returning_or_conflict::<M>(executor, &sql, params, &pk_value).await
}

/// Shared restore by primary-key value.
async fn restore_impl<M: Model>(executor: &impl Executor, pk_value: Value) -> Result<M> {
    let column = M::TABLE.soft_delete_column().ok_or_else(|| {
        Error::invalid_query(format!(
            "restore requires a soft-delete column; table {} has none",
            M::TABLE.name
        ))
    })?;
    let mut assignments = vec![Assignment::Null(column.name)];
    assignments.extend(bump_assignments(&M::TABLE));
    let conditions = vec![
        pk_condition::<M>(pk_value.clone())?,
        Condition::IsNull {
            column: column.name,
            negated: true,
        },
    ];
    let (sql, params) = update_assignments_sql(
        executor.dialect(),
        &M::TABLE,
        &assignments,
        &conditions,
        true,
    )?;
    fetch_returning_or_conflict::<M>(executor, &sql, params, &pk_value).await
}

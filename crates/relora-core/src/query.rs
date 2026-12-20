//! The typed query builder: [`Query<M>`].
//!
//! Start from `Model::query()` (for example `User::query()`), chain
//! filters, ordering, limits, soft-delete scope, and row locking,
//! then finish with a terminal: `fetch_all`, `fetch_one`,
//! `fetch_optional`, `count`, `exists`, offset/keyset pagination
//! (see [`crate::pagination`]), or a guarded builder `update` /
//! `delete`.
//!
//! Every value is bound as a `$n` parameter; identifiers come from
//! model metadata, are validated against it, and are quoted.
//! [`Query::to_sql`] renders the statement with placeholders only —
//! never values — so it is safe to log.

use std::marker::PhantomData;

use crate::condition::{Condition, Order};
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::Model;
use crate::statement::{
    Assignment, Lock, SelectSpec, bump_assignments, count_sql, exists_sql, not_trashed_condition,
    param_assignments, select_locked_sql, update_assignments_sql, validate_query_columns,
};
use crate::value::Value;

/// Soft-delete scope of a query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Trashed {
    /// Default: exclude soft-deleted rows (`deleted_at IS NULL`).
    #[default]
    Exclude,
    /// Include soft-deleted rows (no auto-filter).
    With,
    /// Only soft-deleted rows (`deleted_at IS NOT NULL`).
    Only,
}

/// A typed query over model `M`'s table.
///
/// Builder methods consume and return `self`, so queries chain.
/// Terminals take `&impl Executor`, so the same query runs against
/// a pool or inside a transaction unchanged.
pub struct Query<M> {
    pub(crate) conditions: Vec<Condition>,
    pub(crate) order: Vec<Order>,
    pub(crate) limit: Option<u64>,
    pub(crate) offset: Option<u64>,
    pub(crate) trashed: Trashed,
    pub(crate) lock: Option<Lock>,
    pub(crate) allow_all: bool,
    marker: PhantomData<fn() -> M>,
}

impl<M> Clone for Query<M> {
    fn clone(&self) -> Self {
        Self {
            conditions: self.conditions.clone(),
            order: self.order.clone(),
            limit: self.limit,
            offset: self.offset,
            trashed: self.trashed,
            lock: self.lock,
            allow_all: self.allow_all,
            marker: PhantomData,
        }
    }
}

impl<M: Model> std::fmt::Debug for Query<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Counts only: condition values must never reach logs.
        f.debug_struct("Query")
            .field("table", &M::TABLE.name)
            .field("filters", &self.conditions.len())
            .field("order_terms", &self.order.len())
            .field("limit", &self.limit)
            .field("offset", &self.offset)
            .field("trashed", &self.trashed)
            .field("locked", &self.lock.is_some())
            .field("allow_all", &self.allow_all)
            .finish()
    }
}

impl<M: Model> Default for Query<M> {
    fn default() -> Self {
        Self::new()
    }
}

impl<M: Model> Query<M> {
    /// A new unfiltered query. Prefer `Model::query()`
    /// (`User::query()`), which reads better at call sites.
    #[must_use]
    pub fn new() -> Self {
        Self {
            conditions: Vec::new(),
            order: Vec::new(),
            limit: None,
            offset: None,
            trashed: Trashed::Exclude,
            lock: None,
            allow_all: false,
            marker: PhantomData,
        }
    }

    /// Adds a filter condition. Multiple filters combine with
    /// `AND`; use [`Condition::or`] / [`Condition::negate`] (or
    /// `!condition`) inside one condition for other shapes.
    #[must_use]
    pub fn filter(mut self, condition: Condition) -> Self {
        self.conditions.push(condition);
        self
    }

    /// Adds `condition` only when `enabled` is `true`. The
    /// condition is still constructed eagerly; use
    /// [`Query::filter_opt`] to skip construction.
    #[must_use]
    pub fn filter_if(self, enabled: bool, condition: Condition) -> Self {
        if enabled {
            self.filter(condition)
        } else {
            self
        }
    }

    /// Adds the condition when it is `Some`, for optional filters
    /// built with `Option::map`.
    #[must_use]
    pub fn filter_opt(self, condition: Option<Condition>) -> Self {
        match condition {
            Some(condition) => self.filter(condition),
            None => self,
        }
    }

    /// Appends an `ORDER BY` term, e.g. `User::CREATED_AT.desc()`.
    /// Call repeatedly for multi-column ordering; terms apply in
    /// call order.
    #[must_use]
    pub fn order_by(mut self, order: Order) -> Self {
        self.order.push(order);
        self
    }

    /// Bounds the number of rows returned (`LIMIT $n`, bound).
    /// Ignored by `fetch_one`/`fetch_optional` (which always cap
    /// at two rows to detect duplicates), `count`/`exists`, and
    /// pagination (which sets its own limit).
    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Skips the first `offset` rows (`OFFSET $n`, bound). Pair
    /// with `order_by` for stable results, or use
    /// [`Query::page`](crate::Query::page).
    #[must_use]
    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Includes soft-deleted rows. By default they are excluded
    /// (`deleted_at IS NULL` is added automatically). No-op for
    /// models without a soft-delete column.
    #[must_use]
    pub fn with_trashed(mut self) -> Self {
        self.trashed = Trashed::With;
        self
    }

    /// Returns only soft-deleted rows (`deleted_at IS NOT NULL`).
    ///
    /// Terminals return [`Error::InvalidQuery`] when the model has
    /// no soft-delete column.
    #[must_use]
    pub fn only_trashed(mut self) -> Self {
        self.trashed = Trashed::Only;
        self
    }

    /// Restores the default scope: soft-deleted rows excluded.
    #[must_use]
    pub fn without_trashed(mut self) -> Self {
        self.trashed = Trashed::Exclude;
        self
    }

    /// Locks matched rows `FOR UPDATE` until the transaction ends.
    /// Only meaningful inside a transaction (outside one, the lock
    /// is released as soon as the statement finishes). Applies to
    /// `fetch_all`/`fetch_one`/`fetch_optional`; `count`/`exists`
    /// ignore locking, and pagination and builder writes reject
    /// it with [`Error::InvalidQuery`].
    #[must_use]
    pub fn for_update(mut self) -> Self {
        self.lock = Some(Lock {
            update: true,
            skip_locked: self.lock.is_some_and(|lock| lock.skip_locked),
            no_wait: self.lock.is_some_and(|lock| lock.no_wait),
        });
        self
    }

    /// Locks matched rows `FOR SHARE` until the transaction ends.
    #[must_use]
    pub fn for_share(mut self) -> Self {
        self.lock = Some(Lock {
            update: false,
            skip_locked: self.lock.is_some_and(|lock| lock.skip_locked),
            no_wait: self.lock.is_some_and(|lock| lock.no_wait),
        });
        self
    }

    /// Skips rows locked by other transactions instead of waiting
    /// (`SKIP LOCKED`). Implies `FOR UPDATE` when no lock was set.
    /// Cannot be combined with [`Query::no_wait`].
    #[must_use]
    pub fn skip_locked(mut self) -> Self {
        let mut lock = self.lock.unwrap_or(Lock {
            update: true,
            skip_locked: false,
            no_wait: false,
        });
        lock.skip_locked = true;
        self.lock = Some(lock);
        self
    }

    /// Fails immediately instead of waiting for locked rows
    /// (`NOWAIT`). Implies `FOR UPDATE` when no lock was set.
    /// Cannot be combined with [`Query::skip_locked`].
    #[must_use]
    pub fn no_wait(mut self) -> Self {
        let mut lock = self.lock.unwrap_or(Lock {
            update: true,
            skip_locked: false,
            no_wait: false,
        });
        lock.no_wait = true;
        self.lock = Some(lock);
        self
    }

    /// Permits a builder `update` / `delete` / `force_delete` with
    /// no `filter(...)`, i.e. touching every row in scope. Without
    /// this, unfiltered writes are rejected as a safety guard. The
    /// soft-delete auto-filter does not count as a filter.
    #[must_use]
    pub fn allow_all(mut self) -> Self {
        self.allow_all = true;
        self
    }

    /// Renders the `SELECT` statement with `$n` placeholders and
    /// no values, for logging and debugging.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for columns that do not
    /// belong to the model, `only_trashed` on a model without a
    /// soft-delete column, or conflicting lock flags.
    pub fn to_sql(&self) -> Result<String> {
        let (sql, _) = self.build_select(self.limit, self.offset, &self.order)?;
        Ok(sql)
    }

    /// Fetches every matching row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query (see
    /// [`Query::to_sql`]) or a database/decode error.
    pub async fn fetch_all(self, executor: &impl Executor) -> Result<Vec<M>> {
        let (sql, params) = self.build_select(self.limit, self.offset, &self.order)?;
        executor
            .fetch_models(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// Fetches the single matching row.
    ///
    /// The fetch is capped at two rows so duplicates are detected
    /// cheaply; any explicit `limit` is ignored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when nothing matches,
    /// [`Error::MultipleRows`] when more than one row does, or
    /// [`Error::InvalidQuery`] for an invalid query.
    pub async fn fetch_one(self, executor: &impl Executor) -> Result<M> {
        let (sql, params) =
            self.build_select(Some(Self::single_limit()), self.offset, &self.order)?;
        executor
            .fetch_one_model(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// Fetches the single matching row, or `None`. Like
    /// [`Query::fetch_one`], any explicit `limit` is ignored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MultipleRows`] when more than one row
    /// matches, or [`Error::InvalidQuery`] for an invalid query.
    pub async fn fetch_optional(self, executor: &impl Executor) -> Result<Option<M>> {
        let (sql, params) =
            self.build_select(Some(Self::single_limit()), self.offset, &self.order)?;
        executor
            .fetch_optional_model(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// Counts matching rows. Ordering, limit, offset, and locking
    /// are ignored; filters and soft-delete scope apply.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database error.
    pub async fn count(self, executor: &impl Executor) -> Result<u64> {
        let conditions = self.effective_conditions()?;
        let (sql, params) = count_sql(&M::TABLE, &conditions)?;
        let count = executor
            .fetch_scalar_i64(crate::sql::Sql::from_generated(&sql), params)
            .await?;
        match count {
            Some(value) => {
                u64::try_from(value).map_err(|_| Error::decode("count", "negative row count"))
            }
            None => Err(Error::decode("count", "count query returned no row")),
        }
    }

    /// Returns `true` when at least one row matches. Ordering,
    /// limit, offset, and locking are ignored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database error.
    pub async fn exists(self, executor: &impl Executor) -> Result<bool> {
        let conditions = self.effective_conditions()?;
        let (sql, params) = exists_sql(&M::TABLE, &conditions)?;
        Ok(executor
            .fetch_scalar_i64(crate::sql::Sql::from_generated(&sql), params)
            .await?
            .is_some())
    }

    /// Updates every matching row with `update`, returning the
    /// affected row count.
    ///
    /// `updated_at` is bumped to `NOW()` and `version` incremented
    /// when the model declares them (`UpdateX` excludes managed
    /// columns, so the bump always applies; an otherwise-empty
    /// update is a touch). Soft-deleted rows are excluded unless
    /// the scope says otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when no `filter(...)` was
    /// given and [`Query::allow_all`] was not called, when
    /// ordering/limit/offset/locking were set (unsupported for
    /// `UPDATE`), or when there is nothing to set.
    pub async fn update(self, executor: &impl Executor, update: M::Update) -> Result<u64> {
        self.check_write("update")?;
        let mut assignments = param_assignments(M::update_values(&update));
        assignments.extend(bump_assignments(&M::TABLE));
        let conditions = self.effective_conditions()?;
        let (sql, params) = update_assignments_sql(&M::TABLE, &assignments, &conditions, false)?;
        executor
            .execute(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// Deletes every matching row, returning the affected count.
    ///
    /// For soft-deletable models this stamps `deleted_at = NOW()`
    /// (plus the usual `updated_at`/`version` bumps) and only
    /// touches rows not already trashed, whatever the scope. For
    /// other models it is a hard `DELETE`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] under the same guard rules
    /// as [`Query::update`].
    pub async fn delete(self, executor: &impl Executor) -> Result<u64> {
        self.check_write("delete")?;
        let mut conditions = self.effective_conditions()?;
        if let Some(column) = M::TABLE.soft_delete_column() {
            if let Some(not_trashed) = not_trashed_condition(&M::TABLE) {
                conditions.push(not_trashed);
            }
            let mut assignments = vec![Assignment::Now(column.name)];
            assignments.extend(bump_assignments(&M::TABLE));
            let (sql, params) =
                update_assignments_sql(&M::TABLE, &assignments, &conditions, false)?;
            executor
                .execute(crate::sql::Sql::from_generated(&sql), params)
                .await
        } else {
            validate_query_columns(&M::TABLE, &conditions, &[])?;
            let (sql, params) = crate::sql::delete_sql(&M::TABLE, &conditions, false)?;
            executor
                .execute(crate::sql::Sql::from_generated(&sql), params)
                .await
        }
    }

    /// Hard-deletes every matching row, returning the affected
    /// count, even for soft-deletable models.
    ///
    /// The soft-delete scope still applies: by default trashed
    /// rows are excluded, so pair with
    /// [`Query::with_trashed`] or [`Query::only_trashed`] to purge
    /// trashed rows.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] under the same guard rules
    /// as [`Query::update`].
    pub async fn force_delete(self, executor: &impl Executor) -> Result<u64> {
        self.check_write("force_delete")?;
        let conditions = self.effective_conditions()?;
        validate_query_columns(&M::TABLE, &conditions, &[])?;
        let (sql, params) = crate::sql::delete_sql(&M::TABLE, &conditions, false)?;
        executor
            .execute(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// Limit for single-row fetches: always two rows, so
    /// duplicates are detected. An explicit `limit(...)` is
    /// ignored by `fetch_one`/`fetch_optional` (including
    /// `limit(0)`, which would otherwise make every fetch
    /// spuriously empty).
    pub(crate) const fn single_limit() -> u64 {
        2
    }

    /// Rejects row locking for terminals that cannot honor it
    /// (pagination), instead of silently dropping the clause.
    pub(crate) fn reject_locking(&self, operation: &str) -> Result<()> {
        if self.lock.is_some() {
            return Err(Error::invalid_query(format!(
                "{operation} does not support row locking                  (for_update/for_share/skip_locked/no_wait);                  fetch the page, then lock rows by primary key                  inside a transaction"
            )));
        }
        Ok(())
    }

    /// User filters plus the soft-delete auto-filter for the scope.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for `only_trashed` on a
    /// model without a soft-delete column.
    pub(crate) fn effective_conditions(&self) -> Result<Vec<Condition>> {
        let mut conditions = self.conditions.clone();
        match self.trashed {
            Trashed::Exclude => {
                if let Some(condition) = not_trashed_condition(&M::TABLE) {
                    conditions.push(condition);
                }
            }
            Trashed::With => {}
            Trashed::Only => match M::TABLE.soft_delete_column() {
                Some(column) => conditions.push(Condition::IsNull {
                    column: column.name,
                    negated: true,
                }),
                None => {
                    return Err(Error::invalid_query(format!(
                        "only_trashed requires a soft-delete column; table {} has none",
                        M::TABLE.name
                    )));
                }
            },
        }
        Ok(conditions)
    }

    /// Builds the `SELECT` for the given limit/offset/order,
    /// applying filters, soft-delete scope, and locking.
    pub(crate) fn build_select(
        &self,
        limit: Option<u64>,
        offset: Option<u64>,
        order: &[Order],
    ) -> Result<(String, Vec<Value>)> {
        let conditions = self.effective_conditions()?;
        select_locked_sql(
            &M::TABLE,
            &SelectSpec {
                conditions: &conditions,
                order,
                limit,
                offset,
                lock: self.lock,
            },
        )
    }

    /// Guard shared by builder writes: a filter (or `allow_all`)
    /// is required, and select-only modifiers are rejected rather
    /// than silently ignored.
    fn check_write(&self, operation: &str) -> Result<()> {
        if self.conditions.is_empty() && !self.allow_all {
            return Err(Error::invalid_query(format!(
                "builder {operation} without filter() would touch every row; \
                 add a filter or call allow_all()"
            )));
        }
        if !self.order.is_empty() || self.limit.is_some() || self.offset.is_some() {
            return Err(Error::invalid_query(format!(
                "builder {operation} does not support order_by/limit/offset"
            )));
        }
        if self.lock.is_some() {
            return Err(Error::invalid_query(format!(
                "builder {operation} does not support row locking"
            )));
        }
        Ok(())
    }
}

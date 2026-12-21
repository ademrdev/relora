//! [`Query`] terminals: fetch/stream/count/exists and
//! guarded builder writes, plus the shared select-building
//! helpers they (and joins/aggregates) use.

use crate::condition::{Condition, Order};
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::{Executor, ModelStream};
use crate::model::Model;
use crate::statement::{
    Assignment, SelectSpec, bump_assignments, count_sql, exists_sql, not_trashed_condition,
    param_assignments, select_locked_sql, update_assignments_sql, validate_query_columns,
};
use crate::value::Value;

use super::{Query, Trashed};

impl<M: Model> Query<M> {
    /// Renders the `SELECT` statement with `$n` placeholders and
    /// no values, for logging and debugging.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for columns that do not
    /// belong to the model, `only_trashed` on a model without a
    /// soft-delete column, or conflicting lock flags.
    pub fn to_sql(&self) -> Result<String> {
        self.to_sql_for(Dialect::Postgres)
    }

    /// Like [`Query::to_sql`], rendering for `dialect` (for
    /// example `Dialect::Sqlite` placeholders and NULL ordering).
    ///
    /// # Errors
    ///
    /// See [`Query::to_sql`]; also row locking on SQLite.
    pub fn to_sql_for(&self, dialect: Dialect) -> Result<String> {
        let (sql, _) = self.build_select_for(dialect, self.limit, self.offset, &self.order)?;
        Ok(sql)
    }

    /// Fetches every matching row.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query (see
    /// [`Query::to_sql`]) or a database/decode error.
    pub async fn fetch_all(self, executor: &impl Executor) -> Result<Vec<M>> {
        let (sql, params) =
            self.build_select_for(executor.dialect(), self.limit, self.offset, &self.order)?;
        executor
            .fetch_models(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// Streams every matching row one at a time, without loading
    /// the whole result set into memory.
    ///
    /// Filters, soft-delete scope, ordering, limit, and offset
    /// apply exactly as in [`Query::fetch_all`]. The returned
    /// stream is `Stream<Item = Result<M>>` (see
    /// [`ModelStream`]); poll it with `futures-util`'s
    /// `StreamExt::next` / `TryStreamExt`, or manually. Nothing
    /// executes until the stream is first polled. `M` must be
    /// `'static` (backends produce rows from a task owning the
    /// connection); model structs satisfy this trivially.
    ///
    /// Semantics:
    ///
    /// - **Backpressure.** Delivery is poll-driven with a small
    ///   bounded buffer: rows are decoded as they arrive from
    ///   Postgres and at most a handful are held in memory,
    ///   however large the result. (The server may still run
    ///   ahead into socket buffers; there is no server-side
    ///   cursor, so this bounds client memory, not server
    ///   work.)
    /// - **Connection.** The stream holds one connection — a
    ///   pooled connection for `Database`, the transaction's
    ///   connection for `Transaction` — until it is exhausted
    ///   or dropped. With a one-connection pool, other queries
    ///   wait meanwhile. Inside a transaction, consume or drop
    ///   the stream before issuing other statements on that
    ///   transaction; they serialize behind the stream and
    ///   would otherwise wait for it.
    /// - **Early drop / cancellation.** Dropping the stream
    ///   (breaking out of the loop) stops delivery and releases
    ///   the connection back to the pool / transaction, which
    ///   stays usable. The in-flight statement is not cancelled
    ///   server-side (sqlx sends no Postgres cancel request);
    ///   its remaining output is drained before the connection's
    ///   next use, so a very expensive query can keep that one
    ///   connection busy until it finishes server-side — bound
    ///   it with `statement_timeout` where that matters.
    /// - **Errors.** An invalid query fails eagerly (the `Err`
    ///   return). Execution, decode, and model-mapping failures
    ///   arrive as stream items: rows before the failure are
    ///   delivered first, then one terminal `Err`, then the
    ///   stream ends. Inside a transaction a database error
    ///   aborts the transaction as usual.
    /// - **Locking.** `for_update` / `for_share` / `skip_locked`
    ///   / `no_wait` are honored as in `fetch_all`: only
    ///   meaningful inside a transaction, locks are taken as
    ///   rows are scanned and held until the transaction ends —
    ///   dropping the stream early does not release them.
    ///
    /// Streaming is defined for plain model queries only;
    /// join and aggregate/grouped streaming are deferred (use
    /// their `fetch_all` terminals).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] eagerly for an invalid
    /// query (see [`Query::to_sql`]); all other failures are
    /// stream items.
    pub fn fetch_stream(self, executor: &impl Executor) -> Result<ModelStream<'_, M>>
    where
        M: 'static,
    {
        let (sql, params) =
            self.build_select_for(executor.dialect(), self.limit, self.offset, &self.order)?;
        Ok(executor.stream_models(crate::sql::OwnedSql::from_generated(sql), params))
    }

    /// Fetches the single matching row.
    ///
    /// The fetch is capped at two rows so duplicates are detected
    /// cheaply; any explicit `limit` is ignored, but `offset`
    /// applies (pair it with `order_by`).
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when nothing matches,
    /// [`Error::MultipleRows`] when more than one row does, or
    /// [`Error::InvalidQuery`] for an invalid query.
    pub async fn fetch_one(self, executor: &impl Executor) -> Result<M> {
        let (sql, params) = self.build_select_for(
            executor.dialect(),
            Some(Self::single_limit()),
            self.offset,
            &self.order,
        )?;
        executor
            .fetch_one_model(crate::sql::Sql::from_generated(&sql), params)
            .await
    }

    /// Fetches the single matching row, or `None`. Like
    /// [`Query::fetch_one`], any explicit `limit` is ignored
    /// and `offset` applies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MultipleRows`] when more than one row
    /// matches, or [`Error::InvalidQuery`] for an invalid query.
    pub async fn fetch_optional(self, executor: &impl Executor) -> Result<Option<M>> {
        let (sql, params) = self.build_select_for(
            executor.dialect(),
            Some(Self::single_limit()),
            self.offset,
            &self.order,
        )?;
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
        let (sql, params) = count_sql(executor.dialect(), &M::TABLE, &conditions)?;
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
        let (sql, params) = exists_sql(executor.dialect(), &M::TABLE, &conditions)?;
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
        let (sql, params) = update_assignments_sql(
            executor.dialect(),
            &M::TABLE,
            &assignments,
            &conditions,
            false,
        )?;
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
            let (sql, params) = update_assignments_sql(
                executor.dialect(),
                &M::TABLE,
                &assignments,
                &conditions,
                false,
            )?;
            executor
                .execute(crate::sql::Sql::from_generated(&sql), params)
                .await
        } else {
            validate_query_columns(&M::TABLE, &conditions, &[])?;
            let (sql, params) =
                crate::sql::delete_sql_for(executor.dialect(), &M::TABLE, &conditions, false)?;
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
        let (sql, params) =
            crate::sql::delete_sql_for(executor.dialect(), &M::TABLE, &conditions, false)?;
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
                "{operation} does not support row locking (for_update/for_share/skip_locked/no_wait); fetch the page, then lock rows by primary key inside a transaction"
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
    pub(crate) fn build_select_for(
        &self,
        dialect: Dialect,
        limit: Option<u64>,
        offset: Option<u64>,
        order: &[Order],
    ) -> Result<(String, Vec<Value>)> {
        let conditions = self.effective_conditions()?;
        select_locked_sql(
            dialect,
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

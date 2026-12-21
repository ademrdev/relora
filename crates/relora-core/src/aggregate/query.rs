//! Ungrouped aggregate execution: [`AggregateQuery`] plus the
//! direct [`Query`] terminals (`sum`, `avg`, `min`, `max`,
//! `count_column`, `count_distinct`) that delegate to it.

use std::marker::PhantomData;

use super::{AggExpr, Aggregate, MinMax, Numeric, coerce_agg_value};
use crate::condition::Condition;
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::{Column, Model};
use crate::query::Query;
use crate::sql::quote_ident;
use crate::statement::{check_column, validate_query_columns};
use crate::value::Value;

/// An ungrouped aggregate query: a [`Query`] plus one
/// [`Aggregate`] expression. Fetch it, or render its
/// value-free SQL with [`AggregateQuery::to_sql`].
pub struct AggregateQuery<M, O> {
    query: Query<M>,
    expr: AggExpr,
    decode: fn(Value, &str) -> Result<O>,
    marker: PhantomData<fn() -> (M, O)>,
}

impl<M: Model, O> std::fmt::Debug for AggregateQuery<M, O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AggregateQuery")
            .field("table", &M::TABLE.name)
            .field("expr", &self.expr)
            .field("filters", &self.query.conditions.len())
            .finish_non_exhaustive()
    }
}

impl<M: Model, O> AggregateQuery<M, O> {
    /// Renders the aggregate `SELECT` with `$n` placeholders and
    /// no values, for logging and debugging.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for columns that do not
    /// belong to the model or `only_trashed` on a model without
    /// a soft-delete column.
    pub fn to_sql(&self) -> Result<String> {
        self.to_sql_for(Dialect::Postgres)
    }

    /// Like [`AggregateQuery::to_sql`], rendering for `dialect`.
    ///
    /// # Errors
    ///
    /// See [`AggregateQuery::to_sql`].
    pub fn to_sql_for(&self, dialect: Dialect) -> Result<String> {
        Ok(build_aggregate_sql(dialect, &self.query, self.expr)?.0)
    }

    /// Runs the aggregate and returns its single value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query, or
    /// a database/decode error.
    pub async fn fetch(self, executor: &impl Executor) -> Result<O> {
        let dialect = executor.dialect();
        let (sql, params) = build_aggregate_sql(dialect, &self.query, self.expr)?;
        let rows = executor
            .fetch_rows(crate::sql::Sql::from_generated(&sql), params)
            .await?;
        let mut rows = rows.into_iter();
        let row = rows
            .next()
            .ok_or_else(|| Error::decode(self.expr.label(), "aggregate query returned no row"))?;
        if rows.next().is_some() {
            return Err(Error::decode(
                self.expr.label(),
                "aggregate query returned more than one row",
            ));
        }
        let mut values = row.into_values().into_iter();
        let value = values.next().ok_or_else(|| {
            Error::decode(self.expr.label(), "aggregate query returned no column")
        })?;
        (self.decode)(
            coerce_agg_value::<M>(dialect, self.expr, value)?,
            self.expr.label(),
        )
    }
}

/// Builds `SELECT <expr> AS "agg_value" FROM <table> WHERE
/// <filters + soft-delete scope>`, validating every referenced
/// column against the model metadata.
pub(crate) fn build_aggregate_sql<M: Model>(
    dialect: Dialect,
    query: &Query<M>,
    expr: AggExpr,
) -> Result<(String, Vec<Value>)> {
    let conditions = query.effective_conditions()?;
    validate_query_columns(&M::TABLE, &conditions, &[])?;
    if let Some(column) = expr.column() {
        check_column(&M::TABLE, column)?;
    }
    let mut params = Vec::new();
    let mut sql = format!(
        "SELECT {} AS \"agg_value\" FROM {}",
        expr.render_select_for(dialect)?,
        quote_ident(M::TABLE.name)?
    );
    let filters = Condition::write_all_for(dialect, &conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    Ok((sql, params))
}

impl<M: Model> Query<M> {
    /// Attaches an aggregate expression (`User::AGE.sum()`,
    /// [`crate::count`], ...) to this query, keeping its filters and
    /// soft-delete scope. Ordering/limit/offset/locking are
    /// ignored, as for `count`/`exists`.
    #[must_use]
    pub fn aggregate<O, C>(self, aggregate: Aggregate<M, O, C>) -> AggregateQuery<M, O> {
        AggregateQuery {
            query: self,
            expr: aggregate.expr,
            decode: aggregate.decode,
            marker: PhantomData,
        }
    }

    /// Counts rows where `column` is not NULL. Filters and
    /// soft-delete scope apply; ordering/limit/offset/locking
    /// are ignored.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database error.
    pub async fn count_column<T>(
        self,
        column: Column<M, T>,
        executor: &impl Executor,
    ) -> Result<u64> {
        self.aggregate(column.count()).fetch(executor).await
    }

    /// Counts distinct non-NULL values of `column`. Filters and
    /// soft-delete scope apply.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database error.
    pub async fn count_distinct<T>(
        self,
        column: Column<M, T>,
        executor: &impl Executor,
    ) -> Result<u64> {
        self.aggregate(column.count_distinct())
            .fetch(executor)
            .await
    }

    /// Sums `column`, skipping NULLs; `None` when no row (or
    /// only NULLs) matches. See the module docs for the exact
    /// result type per column type (`i64` columns sum to
    /// `Option<i128>`, exactly).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database/decode error.
    pub async fn sum<T: Numeric>(
        self,
        column: Column<M, T>,
        executor: &impl Executor,
    ) -> Result<Option<T::Sum>> {
        self.aggregate(column.sum()).fetch(executor).await
    }

    /// Averages `column`, skipping NULLs, as `Option<f64>`;
    /// `None` when no row (or only NULLs) matches.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database error.
    pub async fn avg<T: Numeric>(
        self,
        column: Column<M, T>,
        executor: &impl Executor,
    ) -> Result<Option<f64>> {
        self.aggregate(column.avg()).fetch(executor).await
    }

    /// Minimum of `column`, skipping NULLs; `None` when no row
    /// (or only NULLs) matches.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database/decode error.
    pub async fn min<T: MinMax>(
        self,
        column: Column<M, T>,
        executor: &impl Executor,
    ) -> Result<Option<T::Output>> {
        self.aggregate(column.min()).fetch(executor).await
    }

    /// Maximum of `column`, skipping NULLs; `None` when no row
    /// (or only NULLs) matches.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database/decode error.
    pub async fn max<T: MinMax>(
        self,
        column: Column<M, T>,
        executor: &impl Executor,
    ) -> Result<Option<T::Output>> {
        self.aggregate(column.max()).fetch(executor).await
    }
}

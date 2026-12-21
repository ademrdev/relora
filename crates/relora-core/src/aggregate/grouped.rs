//! Grouped aggregates: `GROUP BY` one typed column, optional
//! `HAVING` comparisons over aggregate expressions, ordering by
//! group key or aggregate value, and bound limit/offset.
//!
//! ```ignore
//! let revenue: Vec<(String, Option<i128>)> = Order::query()
//!     .filter(Order::PAID.eq(true))
//!     .group_by(Order::STATUS)
//!     .having(count().ge(2))
//!     .order_by_value_desc()
//!     .limit(10)
//!     .aggregate(Order::TOTAL.sum())
//!     .fetch(&db)
//!     .await?;
//! ```
//!
//! Multi-column `GROUP BY`, grouping sets/rollup/cube, and
//! multiple aggregates per query are deferred; run one grouped
//! query per aggregate (or raw SQL) for those shapes.

use std::fmt::Write as _;
use std::marker::PhantomData;

use super::{AggExpr, Aggregate, GroupKey, Having, coerce_agg_value, count};
use crate::condition::Condition;
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::{Column, Model};
use crate::query::Query;
use crate::sql::quote_ident;
use crate::statement::{check_column, validate_query_columns};
use crate::value::Value;

/// Ordering of grouped results. The group key breaks ties for
/// value ordering, so results are deterministic.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum GroupOrder {
    /// `ORDER BY "agg_key" ASC` (the default).
    #[default]
    KeyAsc,
    /// `ORDER BY "agg_key" DESC`.
    KeyDesc,
    /// Order by the aggregate expression ascending, then key.
    ValueAsc,
    /// Order by the aggregate expression descending, then key.
    ValueDesc,
}

impl GroupOrder {
    /// The `ORDER BY` clause body for aggregate `expr`.
    ///
    /// Value ordering renders the aggregate *expression*
    /// ([`AggExpr::render_compare`]), never the `agg_value`
    /// output alias: the `i64` sum's select rendering carries
    /// `::TEXT` (exact `numeric` decoded into `i128`), so
    /// ordering by the alias would sort sums lexicographically
    /// (`"9" > "10"`). The expression keeps the aggregate's
    /// native Postgres type (`numeric` for `i64` sums), so
    /// ordering is numeric. Key ordering uses the alias (the
    /// key column renders uncast).
    fn as_sql(self, dialect: Dialect, expr: AggExpr) -> Result<String> {
        // SQLite NULL ordering is the opposite of Postgres';
        // spell it out there so grouped ordering matches.
        let (asc_nulls, desc_nulls) = match dialect {
            Dialect::Postgres => ("", ""),
            Dialect::Sqlite => (" NULLS LAST", " NULLS FIRST"),
        };
        Ok(match self {
            Self::KeyAsc => format!("\"agg_key\" ASC{asc_nulls}"),
            Self::KeyDesc => format!("\"agg_key\" DESC{desc_nulls}"),
            Self::ValueAsc => format!(
                "{} ASC{asc_nulls}, \"agg_key\" ASC{asc_nulls}",
                expr.render_compare_for(dialect)?
            ),
            Self::ValueDesc => format!(
                "{} DESC{desc_nulls}, \"agg_key\" ASC{asc_nulls}",
                expr.render_compare_for(dialect)?
            ),
        })
    }
}

/// A `GROUP BY` query over model `M` keyed by a column of type
/// `K`, built by [`Query::group_by`]. Filters and soft-delete
/// scope come from the base query; ordering/limit/offset/
/// locking set on the base query are ignored (use this
/// builder's ordering/limit/offset).
pub struct GroupedQuery<M, K> {
    query: Query<M>,
    key_column: &'static str,
    having: Vec<Having<M>>,
    order: GroupOrder,
    limit: Option<u64>,
    offset: Option<u64>,
    marker: PhantomData<fn() -> (M, K)>,
}

impl<M, K> Clone for GroupedQuery<M, K> {
    fn clone(&self) -> Self {
        Self {
            query: self.query.clone(),
            key_column: self.key_column,
            having: self.having.clone(),
            order: self.order,
            limit: self.limit,
            offset: self.offset,
            marker: PhantomData,
        }
    }
}

impl<M: Model, K> std::fmt::Debug for GroupedQuery<M, K> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Counts and names only: filter/having values must never
        // reach logs.
        f.debug_struct("GroupedQuery")
            .field("table", &M::TABLE.name)
            .field("key_column", &self.key_column)
            .field("filters", &self.query.conditions.len())
            .field("having", &self.having.len())
            .field("limit", &self.limit)
            .field("offset", &self.offset)
            .finish_non_exhaustive()
    }
}

impl<M: Model> Query<M> {
    /// Groups matching rows by `column` for a grouped aggregate:
    /// `Order::query().group_by(Order::STATUS).count(&db)`.
    /// Filters and soft-delete scope carry over; a nullable key
    /// column groups NULLs together under a `None` key.
    #[must_use]
    pub fn group_by<K: GroupKey>(self, column: Column<M, K>) -> GroupedQuery<M, K> {
        GroupedQuery {
            query: self,
            key_column: column.name(),
            having: Vec::new(),
            order: GroupOrder::KeyAsc,
            limit: None,
            offset: None,
            marker: PhantomData,
        }
    }
}

impl<M: Model, K: GroupKey> GroupedQuery<M, K> {
    /// Adds a `HAVING` comparison over an aggregate expression,
    /// e.g. `.having(count().gt(2))` or
    /// `.having(Order::TOTAL.sum().ge(1_000))`. Multiple calls
    /// combine with `AND`; thresholds are bound parameters.
    #[must_use]
    pub fn having(mut self, having: Having<M>) -> Self {
        self.having.push(having);
        self
    }

    /// Orders groups by key ascending (the default). NULL keys
    /// sort last, as in Postgres.
    #[must_use]
    pub fn order_by_key_asc(mut self) -> Self {
        self.order = GroupOrder::KeyAsc;
        self
    }

    /// Orders groups by key descending. NULL keys sort first,
    /// as in Postgres.
    #[must_use]
    pub fn order_by_key_desc(mut self) -> Self {
        self.order = GroupOrder::KeyDesc;
        self
    }

    /// Orders groups by the aggregate value ascending, breaking
    /// ties by key ascending. `NULL` values (all-NULL groups)
    /// sort last, as in Postgres.
    #[must_use]
    pub fn order_by_value_asc(mut self) -> Self {
        self.order = GroupOrder::ValueAsc;
        self
    }

    /// Orders groups by the aggregate value descending (top-N
    /// groups with [`GroupedQuery::limit`]), breaking ties by
    /// key ascending. `NULL` values sort first, as in Postgres.
    #[must_use]
    pub fn order_by_value_desc(mut self) -> Self {
        self.order = GroupOrder::ValueDesc;
        self
    }

    /// Bounds the number of groups returned (`LIMIT $n`, bound).
    #[must_use]
    pub fn limit(mut self, limit: u64) -> Self {
        self.limit = Some(limit);
        self
    }

    /// Skips the first `offset` groups (`OFFSET $n`, bound).
    #[must_use]
    pub fn offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Attaches the aggregate to compute per group
    /// (`Order::TOTAL.sum()`, [`crate::count`], ...).
    #[must_use]
    pub fn aggregate<O, C>(self, aggregate: Aggregate<M, O, C>) -> GroupedAggregateQuery<M, K, O> {
        GroupedAggregateQuery {
            grouped: self,
            expr: aggregate.expr,
            decode: aggregate.decode,
            marker: PhantomData,
            output_marker: PhantomData,
        }
    }

    /// Counts rows per group: `Vec<(key, count)>`. Convenience
    /// for `.aggregate(count()).fetch(executor)`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query or a
    /// database/decode error.
    pub async fn count(self, executor: &impl Executor) -> Result<Vec<(K, u64)>> {
        self.aggregate(count()).fetch(executor).await
    }

    /// Builds the grouped `SELECT` for `expr`, validating the
    /// key, filter, aggregate, and `HAVING` columns against the
    /// model metadata. Parameters bind in clause order: filters,
    /// `HAVING` thresholds, limit, offset.
    fn build_sql(&self, dialect: Dialect, expr: AggExpr) -> Result<(String, Vec<Value>)> {
        let conditions = self.query.effective_conditions()?;
        validate_query_columns(&M::TABLE, &conditions, &[])?;
        check_column(&M::TABLE, self.key_column)?;
        if let Some(column) = expr.column() {
            check_column(&M::TABLE, column)?;
        }
        for having in &self.having {
            if let Some(column) = having.column() {
                check_column(&M::TABLE, column)?;
            }
        }
        let mut params = Vec::new();
        let mut sql = format!(
            "SELECT {} AS \"agg_key\", {} AS \"agg_value\" FROM {}",
            quote_ident(self.key_column)?,
            expr.render_select_for(dialect)?,
            quote_ident(M::TABLE.name)?
        );
        let filters = Condition::write_all_for(dialect, &conditions, &mut params)?;
        if !filters.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&filters);
        }
        let _ = write!(sql, " GROUP BY {}", quote_ident(self.key_column)?);
        if !self.having.is_empty() {
            sql.push_str(" HAVING ");
            for (i, having) in self.having.iter().enumerate() {
                if i > 0 {
                    sql.push_str(" AND ");
                }
                sql.push_str(&having.render_for(dialect, &mut params)?);
            }
        }
        let _ = write!(sql, " ORDER BY {}", self.order.as_sql(dialect, expr)?);
        crate::sql::write_limit_offset(&mut sql, &mut params, dialect, self.limit, self.offset)?;
        Ok((sql, params))
    }
}

/// A grouped aggregate query ready to fetch: one
/// `(group key, aggregate value)` pair per group.
pub struct GroupedAggregateQuery<M, K, O> {
    grouped: GroupedQuery<M, K>,
    expr: AggExpr,
    decode: fn(Value, &str) -> Result<O>,
    marker: PhantomData<fn() -> (M, K)>,
    output_marker: PhantomData<fn() -> O>,
}

impl<M: Model, K, O> std::fmt::Debug for GroupedAggregateQuery<M, K, O> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GroupedAggregateQuery")
            .field("table", &M::TABLE.name)
            .field("key_column", &self.grouped.key_column)
            .field("expr", &self.expr)
            .field("filters", &self.grouped.query.conditions.len())
            .field("having", &self.grouped.having.len())
            .finish_non_exhaustive()
    }
}

impl<M: Model, K: GroupKey, O> GroupedAggregateQuery<M, K, O> {
    /// Renders the grouped `SELECT` with `$n` placeholders and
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

    /// Like [`GroupedAggregateQuery::to_sql`], rendering for
    /// `dialect`.
    ///
    /// # Errors
    ///
    /// See [`GroupedAggregateQuery::to_sql`].
    pub fn to_sql_for(&self, dialect: Dialect) -> Result<String> {
        Ok(self.grouped.build_sql(dialect, self.expr)?.0)
    }

    /// Runs the grouped aggregate, returning one
    /// `(key, value)` pair per group (empty when nothing
    /// matches).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query, or
    /// a database/decode error.
    pub async fn fetch(self, executor: &impl Executor) -> Result<Vec<(K, O)>> {
        let dialect = executor.dialect();
        let (sql, params) = self.grouped.build_sql(dialect, self.expr)?;
        let rows = executor
            .fetch_rows(crate::sql::Sql::from_generated(&sql), params)
            .await?;
        let key_column = self.grouped.key_column;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let mut values = row.into_values().into_iter();
            let key = values.next().ok_or_else(|| {
                Error::decode(key_column, "grouped aggregate row has no key column")
            })?;
            let value = values.next().ok_or_else(|| {
                Error::decode(
                    self.expr.label(),
                    "grouped aggregate row has no value column",
                )
            })?;
            let key = match M::TABLE.column(key_column) {
                Some(meta) => dialect.coerce_decoded(meta, key)?,
                None => key,
            };
            out.push((
                K::decode_key(key, key_column)?,
                (self.decode)(
                    coerce_agg_value::<M>(dialect, self.expr, value)?,
                    self.expr.label(),
                )?,
            ));
        }
        Ok(out)
    }
}

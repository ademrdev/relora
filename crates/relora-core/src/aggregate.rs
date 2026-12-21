//! Typed aggregates: `count`, `sum`, `avg`, `min`, `max`, and
//! `count(DISTINCT ...)`, plus `group_by` / `HAVING` (see
//! [`GroupedQuery`]).
//!
//! Two shapes, same engine. Direct terminals on [`crate::Query`] for the
//! common case:
//!
//! ```ignore
//! let total: Option<i64> = User::query().sum(User::AGE, &db).await?;
//! let adults: u64 = User::query()
//!     .filter(User::AGE.ge(18))
//!     .count_distinct(User::EMAIL, &db)
//!     .await?;
//! ```
//!
//! And aggregate expressions built from column constants
//! (`User::AGE.sum()`), which additionally render value-free SQL
//! via `to_sql`, compare in `HAVING`, and run grouped:
//!
//! ```ignore
//! let by_status: Vec<(String, u64)> = Order::query()
//!     .group_by(Order::STATUS)
//!     .having(count().gt(2))
//!     .aggregate(count())
//!     .fetch(&db)
//!     .await?;
//! ```
//!
//! Filters and soft-delete scope apply exactly as for row
//! fetches: trashed rows are excluded by default,
//! [`crate::Query::with_trashed`] includes them, and
//! [`crate::Query::only_trashed`] aggregates only trashed rows.
//! Ordering, limit, offset, and locking on the base query are
//! ignored by ungrouped aggregates (like `count`/`exists`);
//! grouped queries have their own ordering/limit/offset.
//!
//! # Empty-set semantics
//!
//! An ungrouped aggregate always returns one row, so empty (or
//! all-NULL) input is: `count`/`count_column`/`count_distinct`
//! → `0`; `sum`/`avg`/`min`/`max` → `None`. A grouped aggregate
//! returns no rows for empty input; a group whose aggregated
//! column is all NULL yields `None` (or `0` for counts) for that
//! group. `count_column` and `count_distinct` ignore NULLs, as
//! in Postgres.
//!
//! # Result types (Postgres-honest)
//!
//! | Column | `sum` | `avg` | `min`/`max` |
//! |---|---|---|---|
//! | `i16`/`i32` | `Option<i64>` (`SUM` → `bigint`) | `Option<f64>` | `Option<i16>`/`Option<i32>` |
//! | `i64` | `Option<i128>` (`SUM` → `numeric`, exact) | `Option<f64>` | `Option<i64>` |
//! | `f32`/`f64` | `Option<f64>` (widened before summing) | `Option<f64>` | `Option<f32>`/`Option<f64>` |
//! | other orderable | — (compile error) | — | `Option<T>` |
//!
//! Nullable columns (`Option<T>`) aggregate like `T`; NULLs are
//! skipped by every aggregate. `avg` casts Postgres' `numeric`
//! average to `double precision`, so it is an `f64`
//! approximation of the exact average — documented, not silent.
//! `sum` over `i64` never loses precision or overflows at the
//! `i64` boundary: the exact `numeric` sum is decoded into
//! `i128` (overflow past `i128` would need ~2^64 maximal rows
//! and is a decode error, never truncation).

use std::fmt::Write as _;
use std::marker::PhantomData;

use crate::condition::Op;
use crate::error::Result;
use crate::model::Column;
use crate::sql::quote_ident;
use crate::value::Value;

mod grouped;
mod query;
mod types;
pub use grouped::{GroupedAggregateQuery, GroupedQuery};
pub use query::AggregateQuery;
pub use types::{GroupKey, MinMax, Numeric};
use types::{bind_count, bind_f64, bind_min_max, decode_count, decode_f64_opt};

/// One aggregate expression's SQL shape. Not public API; it
/// appears in the hidden methods of [`Numeric`] / [`MinMax`] /
/// [`GroupKey`].
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AggExpr {
    /// `COUNT(*)`.
    CountStar,
    /// `COUNT("col")` (non-NULL count).
    Count(&'static str),
    /// `COUNT(DISTINCT "col")`.
    CountDistinct(&'static str),
    /// `SUM("col")` over `smallint`/`integer` → `bigint`.
    SumInt(&'static str),
    /// `SUM("col")` over `bigint` → `numeric`.
    SumBigInt(&'static str),
    /// `SUM("col"::DOUBLE PRECISION)` over `real`/`double`.
    SumFloat(&'static str),
    /// `AVG("col")::DOUBLE PRECISION`.
    Avg(&'static str),
    /// `MIN("col")`.
    Min(&'static str),
    /// `MAX("col")`.
    Max(&'static str),
}

impl AggExpr {
    /// The aggregated column, if any (validated against model
    /// metadata before rendering).
    pub(crate) const fn column(&self) -> Option<&'static str> {
        match self {
            Self::CountStar => None,
            Self::Count(column)
            | Self::CountDistinct(column)
            | Self::SumInt(column)
            | Self::SumBigInt(column)
            | Self::SumFloat(column)
            | Self::Avg(column)
            | Self::Min(column)
            | Self::Max(column) => Some(column),
        }
    }

    /// Column label for decode errors (never a value).
    pub(crate) const fn label(&self) -> &'static str {
        match self.column() {
            Some(column) => column,
            None => "count",
        }
    }

    /// Renders the expression for a `SELECT` list. The `bigint`
    /// sum carries `::TEXT` so the exact `numeric` result
    /// decodes into `i128` without a `Decimal` type.
    pub(crate) fn render_select(&self) -> Result<String> {
        let sql = self.render_compare()?;
        Ok(if matches!(self, Self::SumBigInt(_)) {
            format!("{sql}::TEXT")
        } else {
            sql
        })
    }

    /// Renders the expression for a `HAVING` comparison (no
    /// decode cast: the comparison happens in Postgres, in the
    /// aggregate's native type).
    pub(crate) fn render_compare(&self) -> Result<String> {
        Ok(match self {
            Self::CountStar => "COUNT(*)".to_owned(),
            Self::Count(column) => format!("COUNT({})", quote_ident(column)?),
            Self::CountDistinct(column) => {
                format!("COUNT(DISTINCT {})", quote_ident(column)?)
            }
            Self::SumInt(column) | Self::SumBigInt(column) => {
                format!("SUM({})", quote_ident(column)?)
            }
            Self::SumFloat(column) => {
                format!("SUM({}::DOUBLE PRECISION)", quote_ident(column)?)
            }
            Self::Avg(column) => {
                format!("AVG({})::DOUBLE PRECISION", quote_ident(column)?)
            }
            Self::Min(column) => format!("MIN({})", quote_ident(column)?),
            Self::Max(column) => format!("MAX({})", quote_ident(column)?),
        })
    }
}

/// `COUNT(*)` as an aggregate expression, for
/// [`crate::Query::aggregate`], [`GroupedQuery::aggregate`], and
/// `HAVING` comparisons (`count().gt(2)`). The model type is
/// inferred from the query it is passed to.
#[must_use]
pub fn count<M>() -> Aggregate<M, u64, u64> {
    Aggregate {
        expr: AggExpr::CountStar,
        decode: decode_count,
        bind: bind_count,
        marker: PhantomData,
        output_marker: PhantomData,
    }
}

/// A typed aggregate expression over model `M`, built from a
/// column constant (`User::AGE.sum()`) or [`count`]. `O` is the
/// fetched output type; `C` is the `HAVING` comparison type
/// (the inner type for `Option<...>` outputs).
pub struct Aggregate<M, O, C = O> {
    pub(crate) expr: AggExpr,
    pub(crate) decode: fn(Value, &str) -> Result<O>,
    bind: fn(C) -> (Value, Option<&'static str>),
    marker: PhantomData<fn() -> M>,
    output_marker: PhantomData<fn() -> (O, C)>,
}

impl<M, O, C> Clone for Aggregate<M, O, C> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<M, O, C> Copy for Aggregate<M, O, C> {}

impl<M, O, C> std::fmt::Debug for Aggregate<M, O, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Aggregate")
            .field("expr", &self.expr)
            .finish_non_exhaustive()
    }
}

macro_rules! having_comparisons {
    ($($name:ident => $op:ident),+ $(,)?) => {$(
        /// Builds a `HAVING` comparison against this aggregate,
        /// e.g. `User::AGE.sum().gt(100)` or `count().ge(2)`.
        /// The threshold is bound as a parameter, never
        /// interpolated.
        #[must_use]
        pub fn $name(self, value: C) -> Having<M> {
            let (value, cast) = (self.bind)(value);
            Having {
                expr: self.expr,
                op: Op::$op,
                value,
                cast,
                marker: PhantomData,
            }
        }
    )+};
}

impl<M, O, C> Aggregate<M, O, C> {
    having_comparisons!(eq => Eq, ne => Ne, gt => Gt, ge => Ge, lt => Lt, le => Le);
}

/// One `HAVING` comparison over an aggregate of model `M`,
/// built by comparing an [`Aggregate`] (`count().gt(2)`).
/// Multiple `having(...)` calls combine with `AND`.
pub struct Having<M> {
    expr: AggExpr,
    op: Op,
    value: Value,
    cast: Option<&'static str>,
    marker: PhantomData<fn() -> M>,
}

impl<M> Clone for Having<M> {
    fn clone(&self) -> Self {
        Self {
            expr: self.expr,
            op: self.op,
            value: self.value.clone(),
            cast: self.cast,
            marker: PhantomData,
        }
    }
}

impl<M> std::fmt::Debug for Having<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The threshold value must never reach logs.
        f.debug_struct("Having")
            .field("expr", &self.expr)
            .field("op", &self.op)
            .field("value", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl<M> Having<M> {
    /// Renders `EXPR <op> $n[::CAST]`, appending the bound
    /// threshold to `params`.
    pub(crate) fn render(&self, params: &mut Vec<Value>) -> Result<String> {
        let mut sql = self.expr.render_compare()?;
        params.push(self.value.clone());
        let _ = write!(sql, " {} ${}", self.op.as_sql(), params.len());
        if let Some(cast) = self.cast {
            let _ = write!(sql, "::{cast}");
        }
        Ok(sql)
    }

    /// The aggregated column, for metadata validation.
    pub(crate) const fn column(&self) -> Option<&'static str> {
        self.expr.column()
    }
}

impl<M, T> Column<M, T> {
    /// `COUNT("column")`: rows where the column is not NULL.
    #[must_use]
    pub fn count(&self) -> Aggregate<M, u64, u64> {
        Aggregate {
            expr: AggExpr::Count(self.name()),
            decode: decode_count,
            bind: bind_count,
            marker: PhantomData,
            output_marker: PhantomData,
        }
    }

    /// `COUNT(DISTINCT "column")`: distinct non-NULL values.
    #[must_use]
    pub fn count_distinct(&self) -> Aggregate<M, u64, u64> {
        Aggregate {
            expr: AggExpr::CountDistinct(self.name()),
            decode: decode_count,
            bind: bind_count,
            marker: PhantomData,
            output_marker: PhantomData,
        }
    }
}

impl<M, T: Numeric> Column<M, T> {
    /// `SUM("column")`; see the module docs for result types.
    #[must_use]
    pub fn sum(&self) -> Aggregate<M, Option<T::Sum>, T::Sum> {
        Aggregate {
            expr: T::sum_expr(self.name()),
            decode: T::decode_sum,
            bind: T::bind_sum,
            marker: PhantomData,
            output_marker: PhantomData,
        }
    }

    /// `AVG("column")` as `Option<f64>` (Postgres' exact
    /// `numeric` average cast to `double precision`).
    #[must_use]
    pub fn avg(&self) -> Aggregate<M, Option<f64>, f64> {
        Aggregate {
            expr: AggExpr::Avg(self.name()),
            decode: decode_f64_opt,
            bind: bind_f64,
            marker: PhantomData,
            output_marker: PhantomData,
        }
    }
}

impl<M, T: MinMax> Column<M, T> {
    /// `MIN("column")` as `Option<T>` (`None` when empty or
    /// all NULL).
    #[must_use]
    pub fn min(&self) -> Aggregate<M, Option<T::Output>, T::Output> {
        Aggregate {
            expr: AggExpr::Min(self.name()),
            decode: T::decode_min_max,
            bind: bind_min_max::<T>,
            marker: PhantomData,
            output_marker: PhantomData,
        }
    }

    /// `MAX("column")` as `Option<T>` (`None` when empty or
    /// all NULL).
    #[must_use]
    pub fn max(&self) -> Aggregate<M, Option<T::Output>, T::Output> {
        Aggregate {
            expr: AggExpr::Max(self.name()),
            decode: T::decode_min_max,
            bind: bind_min_max::<T>,
            marker: PhantomData,
            output_marker: PhantomData,
        }
    }
}

#[cfg(test)]
mod tests;

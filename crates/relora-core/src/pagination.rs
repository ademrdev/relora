//! Offset and keyset (cursor) pagination for [`Query`].
//!
//! Offset pagination ([`Query::page`]) is simple and supports
//! jumping to arbitrary pages, but pages shift when rows are
//! inserted or deleted between fetches. Keyset pagination
//! ([`Query::cursor_page`]) is value-based and stable under
//! concurrent writes, at the cost of sequential access only.
//!
//! Both append the primary key as an ascending tie-breaker when it
//! is not already in the ordering, so page boundaries are
//! deterministic even when ordering values repeat. Both override
//! any `limit`/`offset` set on the query, and both reject row
//! locking (`for_update`/`for_share`/`skip_locked`/`no_wait`):
//! locking a page is almost never what the caller means, and the
//! count query in offset pagination could not honor it anyway.
//! Fetch the page first, then lock rows by primary key inside a
//! transaction if needed.
///
/// Cursors are unsigned and unencrypted: ordering values are
/// readable by anyone holding the cursor. Ordering a cursor
/// page by a `sensitive` column (including a sensitive primary
/// key used as the tie-breaker) is rejected with
/// [`Error::InvalidQuery`].
use crate::condition::{Direction, Order};
use crate::cursor::{cursor_condition, decode_cursor, encode_cursor};
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::Model;
use crate::query::Query;
use crate::statement::check_column;
use crate::value::Value;

/// One page of offset-paginated results.
pub struct Page<M> {
    /// Rows on this page (at most `per_page`).
    pub items: Vec<M>,
    /// Total matching rows across all pages.
    pub total: u64,
    /// 1-based page number.
    pub page: u64,
    /// Requested page size.
    pub per_page: u64,
}

impl<M> Page<M> {
    /// Total number of pages (0 when there are no rows).
    #[must_use]
    pub const fn total_pages(&self) -> u64 {
        if self.per_page == 0 {
            0
        } else {
            self.total.div_ceil(self.per_page)
        }
    }

    /// `true` when a later page exists.
    #[must_use]
    pub const fn has_next_page(&self) -> bool {
        self.page < self.total_pages()
    }

    /// `true` when an earlier page exists.
    #[must_use]
    pub const fn has_prev_page(&self) -> bool {
        self.page > 1 && self.total > 0
    }
}

impl<M> std::fmt::Debug for Page<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Page")
            .field("items", &self.items.len())
            .field("total", &self.total)
            .field("page", &self.page)
            .field("per_page", &self.per_page)
            .finish()
    }
}

/// One page of keyset-paginated results.
pub struct CursorPage<M> {
    /// Rows on this page (at most the requested page size).
    pub items: Vec<M>,
    /// Cursor for the next page, or `None` when this is the last
    /// page. Pass it back to [`Query::cursor_page`] with the same
    /// filters and ordering. Unsigned and unencrypted: the
    /// ordering values inside are readable by the holder, which
    /// is why ordering by sensitive columns is rejected.
    pub next_cursor: Option<String>,
}

impl<M> std::fmt::Debug for CursorPage<M> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorPage")
            .field("items", &self.items.len())
            .field("has_next_cursor", &self.next_cursor.is_some())
            .finish()
    }
}

impl<M: Model> Query<M> {
    /// Fetches one offset page plus the total matching count.
    ///
    /// `page` is 1-based. Runs two queries (count, then the page
    /// fetch); they are not snapshot-consistent unless run inside
    /// a transaction. Ordering defaults to primary-key ascending,
    /// with the primary key appended as tie-breaker otherwise.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when `per_page` or `page`
    /// is zero, the offset overflows, row locking was set, or the
    /// query is invalid.
    pub async fn page(self, executor: &impl Executor, per_page: u64, page: u64) -> Result<Page<M>> {
        self.reject_locking("page")?;
        if per_page == 0 {
            return Err(Error::invalid_query("per_page must be at least 1"));
        }
        if page == 0 {
            return Err(Error::invalid_query(
                "page is 1-based and must be at least 1",
            ));
        }
        let offset = (page - 1)
            .checked_mul(per_page)
            .ok_or_else(|| Error::invalid_query("page offset overflow"))?;
        let order = self.order_with_pk_tiebreaker()?;
        let total = self.clone().count(executor).await?;
        let (sql, params) =
            self.build_select_for(executor.dialect(), Some(per_page), Some(offset), &order)?;
        let items = executor
            .fetch_models(crate::sql::Sql::from_generated(&sql), params)
            .await?;
        Ok(Page {
            items,
            total,
            page,
            per_page,
        })
    }

    /// Fetches one keyset page after `cursor` (`None` for the
    /// first page).
    ///
    /// Ordering columns must belong to the model, be
    /// non-nullable (NULL ordering would make the cursor
    /// predicate unreliable), not repeat, and not be `sensitive`
    /// (cursor values are readable by the holder); the primary
    /// key is appended as ascending tie-breaker when absent, so
    /// a sensitive primary key also makes cursor pagination
    /// invalid. With no explicit ordering, rows come in
    /// primary-key order. Mixed directions are supported via an
    /// expanded predicate.
    ///
    /// The cursor is unsigned and unencrypted, bound to this
    /// table and ordering, and capped at 4 KiB.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] when `per_page` is zero,
    /// an ordering column is unknown, nullable, duplicated, or
    /// sensitive, row locking was set, the cursor is malformed,
    /// oversized, or was produced by a different
    /// table/ordering, or the query is otherwise invalid.
    pub async fn cursor_page(
        mut self,
        executor: &impl Executor,
        per_page: u64,
        cursor: Option<&str>,
    ) -> Result<CursorPage<M>> {
        self.reject_locking("cursor_page")?;
        if per_page == 0 {
            return Err(Error::invalid_query("per_page must be at least 1"));
        }
        let fetch_limit = per_page
            .checked_add(1)
            .ok_or_else(|| Error::invalid_query("per_page overflow"))?;
        let order = self.cursor_order()?;
        if let Some(cursor) = cursor {
            let values = decode_cursor(cursor, &M::TABLE, &order)?;
            self.conditions.push(cursor_condition(&order, &values));
        }
        let (sql, params) =
            self.build_select_for(executor.dialect(), Some(fetch_limit), None, &order)?;
        let mut items = executor
            .fetch_models::<M>(crate::sql::Sql::from_generated(&sql), params)
            .await?;
        let next_cursor = if items.len() > usize::try_from(per_page).unwrap_or(usize::MAX) {
            items.truncate(usize::try_from(per_page).unwrap_or(usize::MAX));
            match items.last() {
                Some(last) => Some(encode_cursor(
                    &M::TABLE,
                    &order,
                    &order_values::<M>(last, &order)?,
                )?),
                None => None,
            }
        } else {
            None
        };
        Ok(CursorPage { items, next_cursor })
    }

    /// Ordering with the primary key appended as ascending
    /// tie-breaker when not already present.
    fn order_with_pk_tiebreaker(&self) -> Result<Vec<Order>> {
        let pk = M::TABLE.primary_key().ok_or_else(|| {
            Error::invalid_query(format!(
                "table {} has no primary key in its metadata",
                M::TABLE.name
            ))
        })?;
        let mut order = self.order.clone();
        if !order.iter().any(|term| term.column == pk.name) {
            order.push(Order {
                column: pk.name,
                direction: Direction::Asc,
            });
        }
        Ok(order)
    }

    /// Validated ordering for keyset pagination.
    fn cursor_order(&self) -> Result<Vec<Order>> {
        for (i, term) in self.order.iter().enumerate() {
            check_column(&M::TABLE, term.column)?;
            if self.order[..i]
                .iter()
                .any(|seen| seen.column == term.column)
            {
                return Err(Error::invalid_query(format!(
                    "duplicate ordering column {} in cursor pagination",
                    term.column
                )));
            }
            let column = M::TABLE.column(term.column).ok_or_else(|| {
                Error::invalid_query(format!(
                    "column {} does not belong to table {}",
                    term.column,
                    M::TABLE.name
                ))
            })?;
            if column.nullable() {
                return Err(Error::invalid_query(format!(
                    "cursor pagination cannot order by nullable column {}",
                    term.column
                )));
            }
            if column.sensitive() {
                return Err(Error::invalid_query(format!(
                    "cursor pagination cannot order by sensitive column {}: cursor values are readable by the holder",
                    term.column
                )));
            }
        }
        let order = self.order_with_pk_tiebreaker()?;
        // The appended primary-key tie-breaker lands in the
        // cursor too, so a sensitive primary key is rejected
        // even when the caller did not order by it explicitly.
        for term in &order {
            if M::TABLE
                .column(term.column)
                .is_some_and(crate::meta::ColumnMeta::sensitive)
            {
                return Err(Error::invalid_query(format!(
                    "cursor pagination cannot order by sensitive column {}: cursor values are readable by the holder",
                    term.column
                )));
            }
        }
        Ok(order)
    }
}

/// Extracts a model's values for the ordering columns, in order.
fn order_values<M: Model>(model: &M, order: &[Order]) -> Result<Vec<Value>> {
    let values = model.values();
    let mut out = Vec::with_capacity(order.len());
    for term in order {
        let index = M::TABLE
            .columns
            .iter()
            .position(|column| column.name == term.column)
            .ok_or_else(|| {
                Error::invalid_query(format!(
                    "column {} does not belong to table {}",
                    term.column,
                    M::TABLE.name
                ))
            })?;
        let value = values.get(index).cloned().ok_or_else(|| {
            Error::decode(term.column, "model value count does not match metadata")
        })?;
        out.push(value);
    }
    Ok(out)
}

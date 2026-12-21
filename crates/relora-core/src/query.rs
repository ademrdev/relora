//! The typed query builder: [`Query<M>`].
//!
//! Start from `Model::query()` (for example `User::query()`), chain
//! filters, ordering, limits, soft-delete scope, and row locking,
//! then finish with a terminal: `fetch_all`, `fetch_stream`
//! (row-by-row, bounded memory), `fetch_one`,
//! `fetch_optional`, `count`, `exists`, typed aggregates and
//! `group_by`/`HAVING` (see [`crate::aggregate`]),
//! offset/keyset pagination (see [`crate::pagination`]), or a
//! guarded builder `update` / `delete`.
//!
//! Every value is bound as a `$n` parameter; identifiers come from
//! model metadata, are validated against it, and are quoted.
//! [`Query::to_sql`] renders the statement with placeholders only —
//! never values — so it is safe to log.

use std::marker::PhantomData;

use crate::condition::{Condition, Order};
use crate::model::Model;
use crate::statement::{Lock, LockOrigin};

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
    /// Terminals return [`crate::Error::InvalidQuery`] when the model has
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

    /// Locks matched rows `FOR UPDATE` until the transaction ends
    /// (Postgres only: on SQLite, which has no row locking, the
    /// terminal returns [`crate::Error::InvalidQuery`] instead of
    /// silently dropping the lock; use an immediate transaction
    /// there). Only meaningful inside a transaction (outside one,
    /// the lock is released as soon as the statement finishes).
    /// Applies to
    /// `fetch_all`/`fetch_stream`/`fetch_one`/`fetch_optional`;
    /// `count`/`exists`
    /// ignore locking, and pagination and builder writes reject
    /// it with [`crate::Error::InvalidQuery`].
    #[must_use]
    pub fn for_update(mut self) -> Self {
        self.lock = Some(Lock {
            update: true,
            skip_locked: self.lock.is_some_and(|lock| lock.skip_locked),
            no_wait: self.lock.is_some_and(|lock| lock.no_wait),
            origin: LockOrigin::User,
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
            origin: LockOrigin::User,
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
            origin: LockOrigin::User,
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
            origin: LockOrigin::User,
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
}

mod terminals;

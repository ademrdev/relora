//! Typed joins: [`InnerJoinQuery`] and [`LeftJoinQuery`].
//!
//! A join starts from an ordinary [`Query`] and adds one joined
//! model, either through a declared relation descriptor or
//! through an explicit typed column equality:
//!
//! ```ignore
//! // Relation-based: the descriptor pins both models and the
//! // key columns (has_many/has_one: source.local_key =
//! // target.foreign_key; belongs_to: source.foreign_key =
//! // target.local_key).
//! let pairs: Vec<(User, Post)> = User::query()
//!     .inner_join(User::POSTS)
//!     .filter_right(Post::TITLE.contains("rust"))
//!     .fetch_all(&db)
//!     .await?;
//!
//! // Left join: unmatched left rows survive with `None`.
//! let pairs: Vec<(User, Option<Post>)> = User::query()
//!     .left_join(User::POSTS)
//!     .fetch_all(&db)
//!     .await?;
//!
//! // Explicit: no relation declaration needed; both columns
//! // must have the same field type.
//! let pairs = User::query()
//!     .inner_join_on(User::ID.eq_column(Post::AUTHOR_ID))
//!     .fetch_all(&db)
//!     .await?;
//! ```
//!
//! One join per query in this phase: chaining a second join,
//! joining after `include`, including after a join, and
//! aggregating joined pairs are deferred (run the join for
//! pairs, or `include` for nested rows). Relation
//! cardinality is not enforced by a join: a `has_one`
//! relation whose target table holds two matching rows
//! yields two pairs, exactly as SQL would (unlike `include`,
//! which reports that as an error). A null join key never
//! matches — a nullable `belongs_to` foreign key yields
//! `None` on a left join and drops the pair on an inner
//! join. Self-joins work — the two sides are aliased `t0`
//! (left) and `t1` (right) in the generated SQL, and every
//! column reference is alias-qualified, so same-named columns
//! on both sides never collide. Selected columns are aliased
//! `t0_<column>` / `t1_<column>` and decoded positionally into
//! the pair.
//!
//! # Filter and soft-delete semantics
//!
//! Filters set on the base [`Query`] before the join, and
//! `filter_left` after it, are `WHERE` conditions on the left
//! table. `filter_right` is a `WHERE` condition on the right
//! table: on a left join that generally eliminates left rows
//! with no matching right row (exactly as hand-written SQL
//! would), unless the predicate is null-tolerant
//! (`Post::TITLE.is_null()` matches unmatched rows).
//! `match_filter_right` instead restricts which right rows
//! *match* (it renders in the `ON` clause): on a left join a
//! left row whose right rows all fail the match filter
//! survives with `None`. On an inner join the two are
//! equivalent in result.
//!
//! Soft-delete scope is per side and follows the match rule
//! for the right side: by default trashed right rows do not
//! match, so an inner join drops the pair and a left join
//! yields `(left, None)` — never a trashed right row, and
//! never elimination of the left row by the auto-filter.
//! `with_trashed_right()` lets trashed right rows match (and
//! be returned); `only_trashed_right()` matches only trashed
//! right rows. The left scope is the base query's
//! (`with_trashed` / `only_trashed` before the join, or the
//! `*_left` variants after it) and filters left rows in
//! `WHERE` as usual. A side without a soft-delete column has
//! no auto-filter; `only_trashed_*` on such a side is
//! [`crate::Error::InvalidQuery`].
//!
//! Ordering terms from the base query apply to the left side;
//! `order_by_left` / `order_by_right` append terms in call
//! order. `limit` / `offset` bound the joined pairs (set
//! before or after the join; the later call wins).
//! `fetch_one` / `fetch_optional` ignore an explicit limit
//! (capped at two rows) but honor `offset`, as on [`Query`].
//! `count` counts joined pairs, not distinct left rows, and
//! ignores ordering/limit/offset (they are still validated,
//! so an out-of-range limit/offset errors instead of being
//! silently dropped). Right-row presence on a left join is
//! decoded from an explicit marker column (the `ON`
//! equalities re-evaluated), never from a NULL primary key:
//! a matched row with a NULL key is a decode error, not
//! `None`. Row locking
//! (`for_update` and friends on the base query) is rejected
//! with [`crate::Error::InvalidQuery`] rather than silently dropped
//! or applied to both tables.
//!
//! Every value is bound as a `$n` parameter; `to_sql` renders
//! placeholders only. `Debug` shows tables and counts, never
//! filter values.

use std::marker::PhantomData;

use crate::condition::{Condition, Order};
use crate::model::{Column, Model};
use crate::query::{Query, Trashed};
use crate::relation::RelationMeta;

/// Which join a query performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum JoinKind {
    /// `INNER JOIN`: only matching pairs are returned.
    Inner,
    /// `LEFT JOIN`: every left row is returned, with `None`
    /// when no right row matches.
    Left,
}

impl JoinKind {
    /// SQL spelling of the join operator.
    #[must_use]
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Inner => "INNER JOIN",
            Self::Left => "LEFT JOIN",
        }
    }
}

/// An explicit typed join condition: one or more column
/// equalities between models `M` (left) and `N` (right),
/// built with [`Column::eq_column`] and combined with
/// [`JoinOn::and`]:
///
/// ```ignore
/// User::ID.eq_column(Post::AUTHOR_ID)
///     .and(User::TENANT_ID.eq_column(Post::TENANT_ID))
/// ```
///
/// Both columns of an equality must have the same field type,
/// so a mismatched pairing is a compile error. Equality is
/// SQL equality: when both columns are nullable, two NULLs
/// do not match. For a nullable
/// foreign key against a non-nullable key (or differing
/// integer widths), declare a relation and join through its
/// descriptor instead — relation keys are validated against
/// model metadata, not field types.
pub struct JoinOn<M, N> {
    pairs: Vec<(&'static str, &'static str)>,
    marker: PhantomData<fn() -> (M, N)>,
}

impl<M, N> Clone for JoinOn<M, N> {
    fn clone(&self) -> Self {
        Self {
            pairs: self.pairs.clone(),
            marker: PhantomData,
        }
    }
}

/// Column names only; a join condition carries no values.
impl<M, N> std::fmt::Debug for JoinOn<M, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinOn")
            .field("pairs", &self.pairs)
            .finish()
    }
}

impl<M, N> JoinOn<M, N> {
    /// Adds another column equality to the join condition;
    /// all equalities must hold for rows to match (`AND`).
    #[must_use]
    pub fn and(mut self, other: JoinOn<M, N>) -> Self {
        self.pairs.extend(other.pairs);
        self
    }

    /// The `(left_column, right_column)` equalities, in the
    /// order they were added.
    #[must_use]
    pub fn pairs(&self) -> &[(&'static str, &'static str)] {
        &self.pairs
    }
}

impl<M, T> Column<M, T> {
    /// Builds an explicit join equality between this column
    /// (left model `M`) and `other` (right model `N`):
    /// `"t0"."id" = "t1"."author_id"`. Both columns must have
    /// the same field type `T`. Pass the result to
    /// [`Query::inner_join_on`] / [`Query::left_join_on`], or
    /// combine several with [`JoinOn::and`].
    #[must_use]
    pub fn eq_column<N>(&self, other: Column<N, T>) -> JoinOn<M, N> {
        JoinOn {
            pairs: vec![(self.name(), other.name())],
            marker: PhantomData,
        }
    }
}

/// One `ORDER BY` term of a join, tagged with its side so
/// left/right terms interleave in call order.
#[derive(Debug, Clone, Copy)]
struct JoinOrder {
    /// `true` for the right table (`t1`), `false` for left.
    right: bool,
    /// The ordering term.
    order: Order,
}

/// Shared state behind [`InnerJoinQuery`] and
/// [`LeftJoinQuery`]: the base (left) query plus the join
/// shape. The wrappers differ only in their fetch result
/// type, so builder methods are generated for both by macro.
struct JoinState<M, N> {
    /// Base query over the left model: its filters, soft-delete
    /// scope, limit, and offset carry into the join; its
    /// ordering terms seed `order` as left terms.
    base: Query<M>,
    /// Inner or left join.
    kind: JoinKind,
    /// `(left_column, right_column)` equalities for `ON`.
    on: Vec<(&'static str, &'static str)>,
    /// Relation metadata plus the marker's expected metadata,
    /// validated at build time exactly as relation loading
    /// validates it. `None` for an explicit `JoinOn`.
    relation: Option<(RelationMeta, RelationMeta)>,
    /// `WHERE` conditions on the right table.
    right_conditions: Vec<Condition>,
    /// `ON` conditions restricting which right rows match.
    match_conditions: Vec<Condition>,
    /// Soft-delete scope of the right side.
    right_trashed: Trashed,
    /// Ordering terms for both sides, in call order.
    order: Vec<JoinOrder>,
    /// Right-model marker (the left model rides on `base`).
    marker: PhantomData<fn() -> N>,
}

impl<M, N> Clone for JoinState<M, N> {
    fn clone(&self) -> Self {
        Self {
            base: self.base.clone(),
            kind: self.kind,
            on: self.on.clone(),
            relation: self.relation,
            right_conditions: self.right_conditions.clone(),
            match_conditions: self.match_conditions.clone(),
            right_trashed: self.right_trashed,
            order: self.order.clone(),
            marker: PhantomData,
        }
    }
}

impl<M: Model, N: Model> JoinState<M, N> {
    /// Starts a join from `base`, seeding the ordering with
    /// the base query's terms as left-side terms.
    fn new(
        mut base: Query<M>,
        kind: JoinKind,
        on: Vec<(&'static str, &'static str)>,
        relation: Option<(RelationMeta, RelationMeta)>,
    ) -> Self {
        let order = std::mem::take(&mut base.order)
            .into_iter()
            .map(|order| JoinOrder {
                right: false,
                order,
            })
            .collect();
        Self {
            base,
            kind,
            on,
            relation,
            right_conditions: Vec::new(),
            match_conditions: Vec::new(),
            right_trashed: Trashed::Exclude,
            order,
            marker: PhantomData,
        }
    }

    /// Redacted `Debug` shared by both wrappers: tables,
    /// counts, and scopes only, never filter values.
    fn debug(&self, name: &str, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct(name)
            .field("left_table", &M::TABLE.name)
            .field("right_table", &N::TABLE.name)
            .field("kind", &self.kind)
            .field("on_pairs", &self.on.len())
            .field("left_filters", &self.base.conditions.len())
            .field("right_filters", &self.right_conditions.len())
            .field("match_filters", &self.match_conditions.len())
            .field("order_terms", &self.order.len())
            .field("limit", &self.base.limit)
            .field("offset", &self.base.offset)
            .field("left_trashed", &self.base.trashed)
            .field("right_trashed", &self.right_trashed)
            .field("locked", &self.base.lock.is_some())
            .finish()
    }
}

mod build;
mod query;

pub use query::{InnerJoinQuery, LeftJoinQuery};

#[cfg(test)]
mod tests;

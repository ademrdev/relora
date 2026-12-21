//! The join query wrappers ([`InnerJoinQuery`],
//! [`LeftJoinQuery`]), their shared builder methods, and
//! the [`Query`] entry points that create them.

use super::build::JoinSelect;
use super::{JoinKind, JoinOn, JoinOrder, JoinState};
use crate::condition::{Condition, Order};
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::Model;
use crate::query::{Query, Trashed};
use crate::relation::{Relation, RelationKind, RelationMarker};

/// An inner join of `M` (left) with `N` (right), from
/// [`Query::inner_join`] / [`Query::inner_join_on`]. Fetches
/// yield `(M, N)` pairs — one per matching combination, so a
/// left row with three matching right rows appears three
/// times. See the [module docs](crate::join) for filter and
/// soft-delete semantics.
pub struct InnerJoinQuery<M, N> {
    state: JoinState<M, N>,
}

/// A left join of `M` (left) with `N` (right), from
/// [`Query::left_join`] / [`Query::left_join_on`]. Fetches
/// yield `(M, Option<N>)` pairs: every left row appears at
/// least once, with `None` when no right row matches (or the
/// only matches are trashed / match-filtered out). See the
/// [module docs](crate::join) for filter and soft-delete
/// semantics.
pub struct LeftJoinQuery<M, N> {
    state: JoinState<M, N>,
}

impl<M, N> Clone for InnerJoinQuery<M, N> {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
        }
    }
}

impl<M, N> Clone for LeftJoinQuery<M, N> {
    fn clone(&self) -> Self {
        Self {
            state: self.state.clone(),
        }
    }
}

impl<M: Model, N: Model> std::fmt::Debug for InnerJoinQuery<M, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.state.debug("InnerJoinQuery", f)
    }
}

impl<M: Model, N: Model> std::fmt::Debug for LeftJoinQuery<M, N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.state.debug("LeftJoinQuery", f)
    }
}

/// Builder methods shared by both join wrappers. Each method
/// is documented once here and generated for
/// [`InnerJoinQuery`] and [`LeftJoinQuery`] alike.
macro_rules! join_builder {
    ($wrapper:ident) => {
        impl<M: Model, N: Model> $wrapper<M, N> {
            /// Whether this is an inner or a left join.
            #[must_use]
            pub fn kind(&self) -> JoinKind {
                self.state.kind
            }

            /// Adds a `WHERE` filter on the left model, built
            /// from its column constants (e.g.
            /// `User::AGE.ge(18)`). Multiple filters combine
            /// with `AND`. Filters set on the base query before
            /// the join are also left filters.
            #[must_use]
            pub fn filter_left(mut self, condition: Condition) -> Self {
                self.state.base.conditions.push(condition);
                self
            }

            /// Adds a `WHERE` filter on the right model, built
            /// from its column constants. On a left join this
            /// generally eliminates left rows with no matching
            /// right row (as hand-written SQL would); use
            /// [`match_filter_right`](Self::match_filter_right)
            /// to keep unmatched left rows with `None`.
            #[must_use]
            pub fn filter_right(mut self, condition: Condition) -> Self {
                self.state.right_conditions.push(condition);
                self
            }

            /// Restricts which right rows *match* (an `ON`
            /// condition on the right model). On a left join,
            /// a left row whose right rows all fail this
            /// filter survives with `None`; on an inner join
            /// it is equivalent to
            /// [`filter_right`](Self::filter_right).
            #[must_use]
            pub fn match_filter_right(mut self, condition: Condition) -> Self {
                self.state.match_conditions.push(condition);
                self
            }

            /// Appends an `ORDER BY` term on the left model.
            /// Terms apply in call order across both sides;
            /// ordering set on the base query before the join
            /// counts as left terms added first.
            #[must_use]
            pub fn order_by_left(mut self, order: Order) -> Self {
                self.state.order.push(JoinOrder {
                    right: false,
                    order,
                });
                self
            }

            /// Appends an `ORDER BY` term on the right model.
            /// Unmatched right rows sort as NULL (Postgres
            /// defaults: last for `ASC`, first for `DESC`).
            #[must_use]
            pub fn order_by_right(mut self, order: Order) -> Self {
                self.state.order.push(JoinOrder { right: true, order });
                self
            }

            /// Bounds the number of joined pairs returned
            /// (`LIMIT $n`, bound). Overrides a limit set on
            /// the base query; ignored by
            /// `fetch_one`/`fetch_optional`/`count`/`exists`.
            #[must_use]
            pub fn limit(mut self, limit: u64) -> Self {
                self.state.base.limit = Some(limit);
                self
            }

            /// Skips the first `offset` joined pairs
            /// (`OFFSET $n`, bound). Pair with ordering for
            /// stable results.
            #[must_use]
            pub fn offset(mut self, offset: u64) -> Self {
                self.state.base.offset = Some(offset);
                self
            }

            /// Includes soft-deleted left rows. By default
            /// they are excluded, as on [`Query`].
            #[must_use]
            pub fn with_trashed_left(mut self) -> Self {
                self.state.base.trashed = Trashed::With;
                self
            }

            /// Returns only soft-deleted left rows.
            /// [`Error::InvalidQuery`] at fetch time when the
            /// left model has no soft-delete column.
            #[must_use]
            pub fn only_trashed_left(mut self) -> Self {
                self.state.base.trashed = Trashed::Only;
                self
            }

            /// Restores the default left scope: soft-deleted
            /// left rows excluded.
            #[must_use]
            pub fn without_trashed_left(mut self) -> Self {
                self.state.base.trashed = Trashed::Exclude;
                self
            }

            /// Lets soft-deleted right rows match (and be
            /// returned). By default trashed right rows do
            /// not match: an inner join drops the pair, a
            /// left join yields `None` for the right side.
            #[must_use]
            pub fn with_trashed_right(mut self) -> Self {
                self.state.right_trashed = Trashed::With;
                self
            }

            /// Matches only soft-deleted right rows. On a
            /// left join, left rows without a trashed match
            /// survive with `None`.
            /// [`Error::InvalidQuery`] at fetch time when the
            /// right model has no soft-delete column.
            #[must_use]
            pub fn only_trashed_right(mut self) -> Self {
                self.state.right_trashed = Trashed::Only;
                self
            }

            /// Restores the default right scope: soft-deleted
            /// right rows do not match.
            #[must_use]
            pub fn without_trashed_right(mut self) -> Self {
                self.state.right_trashed = Trashed::Exclude;
                self
            }

            /// Renders the join `SELECT` with `$n`
            /// placeholders and no values, for logging and
            /// debugging. The left table is aliased `t0`, the
            /// right `t1`.
            ///
            /// # Errors
            ///
            /// Returns [`Error::InvalidQuery`] for a column
            /// that does not belong to its side's model,
            /// `only_trashed_*` on a model without a
            /// soft-delete column, invalid relation metadata,
            /// or row locking on the base query.
            pub fn to_sql(&self) -> Result<String> {
                self.to_sql_for(Dialect::Postgres)
            }

            /// Like [`Self::to_sql`], rendering for `dialect`.
            ///
            /// # Errors
            ///
            /// See [`Self::to_sql`].
            pub fn to_sql_for(&self, dialect: Dialect) -> Result<String> {
                Ok(self
                    .state
                    .build(dialect, JoinSelect::Pairs, self.state.base.limit)?
                    .0)
            }

            /// Counts joined pairs (not distinct left rows).
            /// Filters and both soft-delete scopes apply;
            /// ordering, limit, and offset are ignored (but
            /// still validated: an out-of-range limit/offset
            /// is [`Error::InvalidQuery`]).
            ///
            /// # Errors
            ///
            /// Returns [`Error::InvalidQuery`] for an invalid
            /// query (see [`to_sql`](Self::to_sql)) or a
            /// database error.
            pub async fn count(self, executor: &impl Executor) -> Result<u64> {
                self.state.count_pairs(executor).await
            }

            /// Returns `true` when at least one joined pair
            /// matches. Ordering, limit, and offset are
            /// ignored (but still validated).
            ///
            /// # Errors
            ///
            /// Returns [`Error::InvalidQuery`] for an invalid
            /// query or a database error.
            pub async fn exists(self, executor: &impl Executor) -> Result<bool> {
                self.state.exists_pair(executor).await
            }
        }
    };
}

join_builder!(InnerJoinQuery);
join_builder!(LeftJoinQuery);

impl<M: Model, N: Model> InnerJoinQuery<M, N> {
    /// Fetches every matching pair.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query
    /// (see [`InnerJoinQuery::to_sql`]) or a database/decode
    /// error. A matched right row whose primary key is NULL
    /// (no primary-key constraint in the schema) is a decode
    /// error rather than a fabricated pair: presence comes
    /// from an explicit marker column, not the key.
    pub async fn fetch_all(self, executor: &impl Executor) -> Result<Vec<(M, N)>> {
        let limit = self.state.base.limit;
        self.state
            .fetch_pairs(executor, limit)
            .await?
            .into_iter()
            .map(|(left, right)| match right {
                Some(right) => Ok((left, right)),
                None => Err(Error::decode(
                    N::TABLE.name,
                    "inner join returned an unmatched right row (presence marker is NULL)",
                )),
            })
            .collect()
    }

    /// Fetches the single matching pair. The fetch is capped
    /// at two rows so duplicates are detected cheaply; any
    /// explicit `limit` is ignored, but `offset` applies
    /// (pair it with ordering).
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when nothing matches,
    /// [`Error::MultipleRows`] when more than one pair does,
    /// or [`Error::InvalidQuery`] for an invalid query.
    pub async fn fetch_one(self, executor: &impl Executor) -> Result<(M, N)> {
        match self.fetch_optional(executor).await? {
            Some(pair) => Ok(pair),
            None => Err(Error::NotFound {
                table: M::TABLE.name.to_owned(),
            }),
        }
    }

    /// Fetches the single matching pair, or `None`. Like
    /// [`InnerJoinQuery::fetch_one`], any explicit `limit`
    /// is ignored and `offset` applies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MultipleRows`] when more than one
    /// pair matches, or [`Error::InvalidQuery`] for an
    /// invalid query.
    pub async fn fetch_optional(self, executor: &impl Executor) -> Result<Option<(M, N)>> {
        let pairs = self
            .state
            .fetch_pairs(executor, Some(Query::<M>::single_limit()))
            .await?;
        if pairs.len() > 1 {
            return Err(Error::MultipleRows {
                table: M::TABLE.name.to_owned(),
            });
        }
        match pairs.into_iter().next() {
            None => Ok(None),
            Some((left, Some(right))) => Ok(Some((left, right))),
            Some((_, None)) => Err(Error::decode(
                N::TABLE.name,
                "inner join returned an unmatched right row (presence marker is NULL)",
            )),
        }
    }
}

impl<M: Model, N: Model> LeftJoinQuery<M, N> {
    /// Fetches every left row with its matching right rows:
    /// one `(M, Some(N))` per match, or a single
    /// `(M, None)` when nothing matches.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for an invalid query
    /// (see [`LeftJoinQuery::to_sql`]) or a database/decode
    /// error.
    pub async fn fetch_all(self, executor: &impl Executor) -> Result<Vec<(M, Option<N>)>> {
        let limit = self.state.base.limit;
        self.state.fetch_pairs(executor, limit).await
    }

    /// Fetches the single resulting pair. The fetch is capped
    /// at two rows so duplicates are detected cheaply; any
    /// explicit `limit` is ignored, but `offset` applies.
    /// Note a left row with two
    /// matching right rows is two pairs, hence
    /// [`Error::MultipleRows`].
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`] when no left row matches,
    /// [`Error::MultipleRows`] when more than one pair does,
    /// or [`Error::InvalidQuery`] for an invalid query.
    pub async fn fetch_one(self, executor: &impl Executor) -> Result<(M, Option<N>)> {
        match self.fetch_optional(executor).await? {
            Some(pair) => Ok(pair),
            None => Err(Error::NotFound {
                table: M::TABLE.name.to_owned(),
            }),
        }
    }

    /// Fetches the single resulting pair, or `None` when no
    /// left row matches. Like [`LeftJoinQuery::fetch_one`],
    /// any explicit `limit` is ignored and `offset` applies.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MultipleRows`] when more than one
    /// pair matches, or [`Error::InvalidQuery`] for an
    /// invalid query.
    pub async fn fetch_optional(self, executor: &impl Executor) -> Result<Option<(M, Option<N>)>> {
        let mut pairs = self
            .state
            .fetch_pairs(executor, Some(Query::<M>::single_limit()))
            .await?;
        match pairs.len() {
            0 => Ok(None),
            1 => Ok(pairs.pop()),
            _ => Err(Error::MultipleRows {
                table: M::TABLE.name.to_owned(),
            }),
        }
    }
}

impl<M: Model> Query<M> {
    /// Inner-joins the target of a declared relation
    /// (`User::query().inner_join(User::POSTS)`), returning an
    /// [`InnerJoinQuery`] whose fetches yield `(M, N)` pairs.
    /// The `ON` equality comes from the relation metadata:
    /// `has_many`/`has_one` join on
    /// `source.local_key = target.foreign_key`,
    /// `belongs_to` on
    /// `source.foreign_key = target.local_key`. The relation
    /// must be declared on `M` — joining the reverse
    /// direction needs the reverse declaration or
    /// [`Query::inner_join_on`]. Filters, ordering, limit,
    /// offset, and soft-delete scope already set on this
    /// query apply to the left side.
    ///
    /// Relation metadata is validated at fetch/`to_sql` time
    /// exactly as relation loading validates it, so a forged
    /// descriptor/marker pairing is
    /// [`Error::InvalidQuery`], never wrong rows.
    #[must_use]
    pub fn inner_join<N: Model, Marker: RelationMarker>(
        self,
        relation: Relation<M, N, Marker>,
    ) -> InnerJoinQuery<M, N> {
        InnerJoinQuery {
            state: JoinState::from_relation(self, JoinKind::Inner, relation),
        }
    }

    /// Left-joins the target of a declared relation
    /// (`User::query().left_join(User::POSTS)`), returning a
    /// [`LeftJoinQuery`] whose fetches yield `(M, Option<N>)`
    /// pairs. See [`Query::inner_join`] for the `ON`
    /// equality and validation, and the
    /// [module docs](crate::join) for how trashed or
    /// match-filtered right rows yield `None` instead of
    /// eliminating the left row.
    #[must_use]
    pub fn left_join<N: Model, Marker: RelationMarker>(
        self,
        relation: Relation<M, N, Marker>,
    ) -> LeftJoinQuery<M, N> {
        LeftJoinQuery {
            state: JoinState::from_relation(self, JoinKind::Left, relation),
        }
    }

    /// Inner-joins model `N` on an explicit typed column
    /// equality (`User::ID.eq_column(Post::AUTHOR_ID)`; see
    /// [`JoinOn`]), with no relation declaration required.
    /// Fetches yield `(M, N)` pairs. Both columns of each
    /// equality must have the same field type.
    #[must_use]
    pub fn inner_join_on<N: Model>(self, on: JoinOn<M, N>) -> InnerJoinQuery<M, N> {
        InnerJoinQuery {
            state: JoinState::new(self, JoinKind::Inner, on.pairs, None),
        }
    }

    /// Left-joins model `N` on an explicit typed column
    /// equality (see [`Query::inner_join_on`] and
    /// [`JoinOn`]). Fetches yield `(M, Option<N>)` pairs.
    #[must_use]
    pub fn left_join_on<N: Model>(self, on: JoinOn<M, N>) -> LeftJoinQuery<M, N> {
        LeftJoinQuery {
            state: JoinState::new(self, JoinKind::Left, on.pairs, None),
        }
    }
}

impl<M: Model, N: Model> JoinState<M, N> {
    /// Builds join state from a relation descriptor: the
    /// `ON` pair is `(local_key, foreign_key)` for
    /// `has_many`/`has_one` and `(foreign_key, local_key)`
    /// for `belongs_to`, always as `(left, right)` columns.
    fn from_relation<Marker: RelationMarker>(
        base: Query<M>,
        kind: JoinKind,
        relation: Relation<M, N, Marker>,
    ) -> Self {
        let meta = relation.meta();
        let pair = match meta.kind {
            RelationKind::HasMany | RelationKind::HasOne => (meta.local_key, meta.foreign_key),
            RelationKind::BelongsTo => (meta.foreign_key, meta.local_key),
        };
        Self::new(base, kind, vec![pair], Some((meta, Marker::META)))
    }
}

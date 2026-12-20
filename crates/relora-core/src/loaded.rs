//! Eager loading: [`Loaded<M, I>`] and the `include` builder.
//!
//! Relations are methods, never fields, so eager loading cannot
//! stash rows inside the model struct. Instead `include` wraps
//! each parent row in [`Loaded`], whose second type parameter is
//! the *include set*: a tuple of per-relation marker types the
//! derive generates (`UserPosts` for `User::POSTS`). The set
//! determines the row's typed slot storage (one
//! `Arc<Marker::Slot>` per marker; see
//! [`IncludeSet`]), so the compiler knows
//! which relations were loaded and each accessor reads a slot
//! of exactly the type it returns:
//!
//! ```ignore
//! let users = User::query()
//!     .include(User::POSTS)
//!     .include(User::PROFILE)
//!     .fetch_all(&db)
//!     .await?; // Vec<Loaded<User, (UserPosts, UserProfile)>>
//! for user in &users {
//!     let posts: &[Loaded<Post>] = user.posts();
//!     let profile: Option<&Loaded<Profile>> = user.profile();
//! }
//! ```
//!
//! The accessor methods (`posts()`, `profile()`) are generated
//! on `Loaded<User, I>` with an [`Includes`]
//! bound, so calling one for a relation that was not included
//! is a compile error, not a runtime `None` or a surprise lazy
//! query. Accessors never query; the only ways to load a
//! relation are `include` here and the generated lazy methods
//! (`user.posts(&db).await`). Each accessor comes from a
//! generated trait (`UserPostsRelation`) next to the model;
//! import it at call sites in other modules.
//!
//! Loading is batched: one `IN (...)` query per included
//! relation for the whole parent set (chunked only past the
//! 60,000-parameter budget), never one query per parent. An
//! empty parent set runs no relation queries at all. Included
//! rows are ordered by target primary key, soft-deleted targets
//! are excluded, and a `has_one`/`belongs_to` relation matching
//! more than one row is [`Error::MultipleRows`](crate::Error).
//! Nested includes (`include(User::POSTS.then(Post::COMMENTS))`)
//! recurse the same way per level; see [`crate::include_spec`].
//! Per-relation ordering, limits, filters, relation counts, and
//! including soft-deleted targets are deferred to later Phase 3
//! tasks; relation ordering is primary-key ascending for now.
//!
//! At most eight relations can be included per level (the
//! include-set tuple arity); including the same relation twice
//! at one level is unsupported — its accessor is ambiguous
//! (compile error) and fetching returns
//! [`Error::InvalidQuery`](crate::Error). Duplicate includes
//! (at any level of a nested spec) and invalid relation
//! metadata are checked before any query runs — including the
//! parent query — so they error even when no parent row would
//! match. The include-set traits are sealed and descriptors
//! are derive-only, so a `Loaded` row claiming an included
//! relation can only come from an actual `include` fetch; see
//! [`crate::include_set`] and [`crate::relation`].

use std::any::Any;
use std::marker::PhantomData;
use std::sync::Arc;

use crate::condition::{Condition, Order};
use crate::error::Result;
use crate::executor::Executor;
use crate::include_set::{AppendInclude, IncludeSet, Includes};
use crate::include_spec::IncludeArg;
use crate::model::Model;
use crate::query::Query;
use crate::relation::RelationMarker;
use crate::relation_load::RelationLoader;

/// One loaded relation's data for one parent row, type-erased
/// while loaders run: `Vec<Loaded<Target, Nested>>` for
/// `has_many`, `Option<Loaded<Target, Nested>>` for the to-one
/// kinds. Shared (`Arc`) so parents with the same key share one
/// slot instead of duplicating rows. Assembly into [`Loaded`]
/// rows downcasts each slot to its marker's typed slot (see
/// [`IncludeSet::from_slots`]), so accessors never downcast and
/// a mistyped slot is a fetch error, not an empty result. Not
/// public API.
#[doc(hidden)]
pub type RelationSlot = Arc<dyn Any + Send + Sync>;

/// A model row plus the relations eager-loaded with it.
///
/// `I` is the include set: `()` when nothing was included (the
/// default, so plain `Loaded<Post>` is a row with no relations),
/// otherwise a tuple of relation marker types in include order.
/// `Loaded` dereferences to the model, so fields read directly
/// (`user.email`); generated accessors expose the included
/// relations (`user.posts()`), and only those — a non-included
/// accessor does not compile. There is no constructor for a
/// non-empty include set: such rows come only from an `include`
/// fetch, which is what makes the accessor guarantee hold.
pub struct Loaded<M, I = ()>
where
    I: IncludeSet,
{
    model: M,
    relations: I::Storage,
    marker: PhantomData<fn() -> I>,
}

impl<M> Loaded<M, ()> {
    /// Wraps a row with no relations loaded.
    #[must_use]
    pub fn new(model: M) -> Self {
        Self {
            model,
            relations: (),
            marker: PhantomData,
        }
    }
}

impl<M, I: IncludeSet> Loaded<M, I> {
    /// Assembles a loaded row from typed slot storage; used by
    /// the include machinery after slot types are checked.
    pub(crate) fn from_parts(model: M, relations: I::Storage) -> Self {
        Self {
            model,
            relations,
            marker: PhantomData,
        }
    }

    /// The wrapped model row.
    #[must_use]
    pub fn model(&self) -> &M {
        &self.model
    }

    /// Unwraps the model row, dropping any loaded relations.
    #[must_use]
    pub fn into_model(self) -> M {
        self.model
    }

    /// Number of relations included with this row.
    #[must_use]
    pub fn included_count(&self) -> usize {
        I::LEN
    }

    /// Typed slot access for generated accessors. The slot type
    /// is fixed by the include set and the sealed `Includes`
    /// proof, and storage was type-checked at assembly, so
    /// this cannot miss or mistype: there is no fallback.
    /// Generated-code plumbing; not called by users.
    #[doc(hidden)]
    #[must_use]
    pub fn relation_slot<Marker, Idx>(&self) -> &Arc<Marker::Slot>
    where
        Marker: RelationMarker,
        I: Includes<Marker, Idx>,
    {
        <I as Includes<Marker, Idx>>::slot(&self.relations)
    }
}

impl<M, I: IncludeSet> std::ops::Deref for Loaded<M, I> {
    type Target = M;

    fn deref(&self) -> &M {
        &self.model
    }
}

impl<M, I: IncludeSet> AsRef<M> for Loaded<M, I> {
    fn as_ref(&self) -> &M {
        &self.model
    }
}

impl<M> From<M> for Loaded<M, ()> {
    fn from(model: M) -> Self {
        Self::new(model)
    }
}

impl<M: Clone, I: IncludeSet> Clone for Loaded<M, I> {
    fn clone(&self) -> Self {
        Self {
            model: self.model.clone(),
            relations: self.relations.clone(),
            marker: PhantomData,
        }
    }
}

/// Counts only: model fields (possibly sensitive) and loaded
/// rows never reach `Debug` output, matching `Query`/`Page`.
impl<M: Model, I: IncludeSet> std::fmt::Debug for Loaded<M, I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Loaded")
            .field("table", &M::TABLE.name)
            .field("included", &I::LEN)
            .finish_non_exhaustive()
    }
}

impl<M: Model> Query<M> {
    /// Eager-loads `relation` for every fetched row, returning
    /// an [`IncludeQuery`] whose terminals yield [`Loaded`] rows.
    /// `relation` is a descriptor (`User::POSTS`) or a nested
    /// spec (`User::POSTS.then(Post::COMMENTS)`; see
    /// [`crate::include_spec`]).
    ///
    /// One batched `IN` query runs per relation in the include
    /// tree (never one per parent, at any depth); an empty
    /// parent set — or an empty intermediate level — runs no
    /// deeper query. Chain `include` again for more relations
    /// (up to eight per level), and keep chaining
    /// filters/ordering/limits on the returned builder exactly
    /// as on [`Query`]. Including the same relation twice at
    /// one level (plain, nested, or both, at any depth) is
    /// unsupported: its accessor is ambiguous (compile error)
    /// and fetching returns `Error::InvalidQuery` before any
    /// query runs, even if no parent would match.
    #[must_use]
    pub fn include<Arg>(self, relation: Arg) -> IncludeQuery<M, (Arg::Entry,)>
    where
        Arg: IncludeArg<M>,
    {
        IncludeQuery {
            query: self,
            loaders: vec![relation.into_loader()],
            marker: PhantomData,
        }
    }
}

/// A query with eager-loaded relations: [`Query`] plus an
/// include set `I`.
///
/// Builder methods mirror [`Query`]'s (filters, ordering, limit,
/// offset, soft-delete scope, locking apply to the parent rows);
/// terminals return [`Loaded`] rows. There is deliberately no
/// `count`/`exists`/builder-write/pagination here — run those on
/// a plain [`Query`], or fetch a page first and include on a
/// follow-up query. Relation targets always exclude soft-deleted
/// rows, whatever the parent scope.
pub struct IncludeQuery<M, I> {
    query: Query<M>,
    loaders: Vec<Box<dyn RelationLoader<M>>>,
    marker: PhantomData<fn() -> I>,
}

impl<M: Model, I> Clone for IncludeQuery<M, I> {
    fn clone(&self) -> Self {
        Self {
            query: self.query.clone(),
            loaders: self
                .loaders
                .iter()
                .map(|loader| loader.clone_loader())
                .collect(),
            marker: PhantomData,
        }
    }
}

/// Table and counts only, like [`Query`]'s `Debug`.
impl<M: Model, I> std::fmt::Debug for IncludeQuery<M, I> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncludeQuery")
            .field("table", &M::TABLE.name)
            .field("includes", &self.loaders.len())
            .finish_non_exhaustive()
    }
}

/// Forwards one [`Query`] builder method to [`IncludeQuery`].
macro_rules! forward_builder {
    ($(#[$doc:meta])* $name:ident($($arg:ident: $ty:ty),*)) => {
        $(#[$doc])*
        #[must_use]
        pub fn $name(mut self, $($arg: $ty),*) -> Self {
            self.query = self.query.$name($($arg),*);
            self
        }
    };
}

impl<M: Model, I> IncludeQuery<M, I> {
    /// Eager-loads another relation; see [`Query::include`].
    /// Including the same relation twice at this level (plain,
    /// nested, or both) is unsupported: its accessor is
    /// ambiguous (compile error) and fetching returns
    /// `Error::InvalidQuery` before any query runs. Merge
    /// nested relations into one spec with `and` instead.
    #[must_use]
    pub fn include<Arg>(
        mut self,
        relation: Arg,
    ) -> IncludeQuery<M, <I as AppendInclude<Arg::Entry>>::Output>
    where
        Arg: IncludeArg<M>,
        I: AppendInclude<Arg::Entry>,
    {
        self.loaders.push(relation.into_loader());
        IncludeQuery {
            query: self.query,
            loaders: self.loaders,
            marker: PhantomData,
        }
    }

    forward_builder!(
        /// Adds a filter condition on the parent rows; see
        /// [`Query::filter`].
        filter(condition: Condition)
    );
    forward_builder!(
        /// Adds `condition` only when `enabled`; see
        /// [`Query::filter_if`].
        filter_if(enabled: bool, condition: Condition)
    );
    forward_builder!(
        /// Adds the condition when it is `Some`; see
        /// [`Query::filter_opt`].
        filter_opt(condition: Option<Condition>)
    );
    forward_builder!(
        /// Appends an `ORDER BY` term for the parent rows; see
        /// [`Query::order_by`]. Included rows are always ordered
        /// by target primary key in this phase.
        order_by(order: Order)
    );
    forward_builder!(
        /// Bounds the number of parent rows; see [`Query::limit`].
        limit(limit: u64)
    );
    forward_builder!(
        /// Skips the first `offset` parent rows; see
        /// [`Query::offset`].
        offset(offset: u64)
    );
    forward_builder!(
        /// Includes soft-deleted parent rows; see
        /// [`Query::with_trashed`]. Relation targets still
        /// exclude soft-deleted rows.
        with_trashed()
    );
    forward_builder!(
        /// Returns only soft-deleted parent rows; see
        /// [`Query::only_trashed`].
        only_trashed()
    );
    forward_builder!(
        /// Restores the default parent scope; see
        /// [`Query::without_trashed`].
        without_trashed()
    );
    forward_builder!(
        /// Locks matched parent rows `FOR UPDATE`; see
        /// [`Query::for_update`]. Relation rows are not locked.
        for_update()
    );
    forward_builder!(
        /// Locks matched parent rows `FOR SHARE`; see
        /// [`Query::for_share`].
        for_share()
    );
    forward_builder!(
        /// Skips locked parent rows; see [`Query::skip_locked`].
        skip_locked()
    );
    forward_builder!(
        /// Fails on locked parent rows; see [`Query::no_wait`].
        no_wait()
    );
}

impl<M: Model, I: IncludeSet> IncludeQuery<M, I> {
    /// Fetches every matching parent row with its included
    /// relations: one query for the parents, then one batched
    /// query per included relation (none when no parents match).
    /// Duplicate includes and invalid relation metadata are
    /// rejected before the parent query runs, so they error
    /// even when no parent matches.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MultipleRows`](crate::Error) when a
    /// to-one relation matches more than one row for a parent,
    /// [`Error::InvalidQuery`](crate::Error) for an invalid
    /// parent query or a duplicate/invalid include, or a
    /// database/decode error.
    pub async fn fetch_all(self, executor: &impl Executor) -> Result<Vec<Loaded<M, I>>> {
        check_loaders(&self.loaders)?;
        let parents = self.query.fetch_all(executor).await?;
        if parents.is_empty() {
            return Ok(Vec::new());
        }
        let slots = load_all(&self.loaders, &parents, executor).await?;
        assemble(parents, slots)
    }

    /// Fetches the single matching parent row with its included
    /// relations. Relation queries run only after the parent is
    /// found; duplicate includes and invalid relation metadata
    /// are rejected before the parent query runs (so they take
    /// precedence over [`Error::NotFound`](crate::Error)).
    ///
    /// # Errors
    ///
    /// Returns [`Error::NotFound`](crate::Error) when nothing
    /// matches, [`Error::MultipleRows`](crate::Error) when more
    /// than one parent (or to-one relation row) matches,
    /// [`Error::InvalidQuery`](crate::Error) for a
    /// duplicate/invalid include, or a database/decode error.
    pub async fn fetch_one(self, executor: &impl Executor) -> Result<Loaded<M, I>> {
        check_loaders(&self.loaders)?;
        let parent = self.query.fetch_one(executor).await?;
        let parents = vec![parent];
        let slots = load_all(&self.loaders, &parents, executor).await?;
        let mut loaded = assemble(parents, slots)?;
        // `assemble` preserves parent count; one parent in, one out.
        match loaded.pop() {
            Some(row) => Ok(row),
            None => Err(crate::error::Error::NotFound {
                table: M::TABLE.name.to_owned(),
            }),
        }
    }

    /// Fetches the single matching parent row with its included
    /// relations, or `None` (running no relation query).
    /// Duplicate includes and invalid relation metadata are
    /// rejected before the parent query runs.
    ///
    /// # Errors
    ///
    /// Returns [`Error::MultipleRows`](crate::Error) when more
    /// than one parent (or to-one relation row) matches,
    /// [`Error::InvalidQuery`](crate::Error) for a
    /// duplicate/invalid include, or a database/decode error.
    pub async fn fetch_optional(self, executor: &impl Executor) -> Result<Option<Loaded<M, I>>> {
        check_loaders(&self.loaders)?;
        let Some(parent) = self.query.fetch_optional(executor).await? else {
            return Ok(None);
        };
        let parents = vec![parent];
        let slots = load_all(&self.loaders, &parents, executor).await?;
        Ok(assemble(parents, slots)?.pop())
    }
}

mod assemble;

pub(crate) use assemble::assemble;
use assemble::{check_loaders, load_all};

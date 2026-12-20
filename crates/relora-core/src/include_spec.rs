//! Nested include specs: `include(User::POSTS.then(Post::COMMENTS))`.
//!
//! A plain `include(User::POSTS)` records the marker `UserPosts`
//! in the parent's include set and yields `&[Loaded<Post>]` from
//! `user.posts()`. [`Relation::then`] instead builds an
//! [`IncludeSpec`] that also eager-loads relations *of the
//! target*: the marker recorded is `UserPosts<(PostComments,)>`
//! (the generated marker is generic over the nested include set,
//! defaulting to `()`), so `user.posts()` yields
//! `&[Loaded<Post, (PostComments,)>]` and `post.comments()` is
//! available on each post — while a nested relation that was not
//! included is a compile error, exactly as at the top level.
//!
//! ```ignore
//! let users = User::query()
//!     .include(
//!         User::POSTS
//!             .then(Post::COMMENTS.then(Comment::AUTHOR)) // deeper: nest in the argument
//!             .and(Post::EDITOR), // sibling: another relation of Post
//!     )
//!     .include(User::PROFILE)
//!     .fetch_all(&db)
//!     .await?;
//! // users: Vec<Loaded<User, (UserPosts<(PostComments<(CommentAuthor,)>, PostEditor)>, UserProfile)>>
//! for user in &users {
//!     for post in user.posts() {
//!         for comment in post.comments() {
//!             let _author = comment.author();
//!         }
//!         let _editor = post.editor();
//!     }
//! }
//! ```
//!
//! Loading is batched per level, never N+1 at any depth: one
//! `IN (...)` query per relation in the spec tree, over every
//! row fetched at the level above (chunked only past the
//! bound-parameter budget). An empty level runs no deeper
//! queries: no parents, no intermediate rows, or all-null keys
//! at any level stop the descent there. Soft-deleted rows are
//! excluded at every level, rows are ordered by target primary
//! key at every level, and a to-one relation matching more than
//! one row is [`Error::MultipleRows`](crate::Error) at any
//! level (checked before deeper queries run). Self-relations
//! and cycles are fine: depth is fixed by the spec's type, so
//! `Employee::REPORTS.then(Employee::REPORTS.then(Employee::MANAGER))`
//! loads exactly three levels however cyclic the data is.
//!
//! Including the same relation twice at one level — plain and
//! nested, nested with different nested sets, or the same nested
//! relation twice via `and` — is unsupported: its accessor is
//! ambiguous and does not compile, and fetching such a query
//! returns [`Error::InvalidQuery`](crate::Error) before running
//! any query (the parent query included, at any depth, even
//! when no parent would match) rather than loading it twice.
//! Merge
//! nested relations into one spec with [`IncludeSpec::and`]
//! instead of including the relation twice. At most eight
//! relations per level (the include-set tuple arity); depth is
//! unbounded by the library (the compiler's recursion limits
//! apply). Per-relation ordering/limits/filters, relation
//! counts, and including soft-deleted targets are deferred;
//! ordering is primary-key ascending at every level for now.

use std::marker::PhantomData;

use crate::include_set::{AppendInclude, IncludeSet};
use crate::model::Model;
use crate::relation::{Relation, RelationMarker, RelationMeta};
use crate::relation_load::{GenericLoader, RelationLoader};

/// Sealing for [`IncludeArg`]: only the two core forms
/// (descriptor, spec) can be include arguments.
mod sealed {
    /// Marker supertrait of [`super::IncludeArg`].
    pub trait Sealed {}
    impl<Source, Target, Marker> Sealed for super::Relation<Source, Target, Marker> {}
    impl<Source, Target, Marker, Nested> Sealed for super::IncludeSpec<Source, Target, Marker, Nested> {}
}

/// How a generated relation marker records a nested include
/// set: `UserPosts` with nested set `J` is `UserPosts<J>`.
///
/// Implemented by the derive for every generated marker;
/// manual implementations are unsupported. It appears only in
/// the bounds of [`Relation::then`] / [`IncludeSpec::and`].
/// Like [`RelationMarker`] it cannot be sealed with a private
/// supertrait (the derive implements it in the user's crate),
/// so loading validates the entry marker's metadata against
/// the descriptor instead: a forged entry whose metadata does
/// not match is an `Error::InvalidQuery` at fetch time, and
/// the sealed include-set traits keep forged markers away from
/// generated accessors.
pub trait IncludeMarker<Nested>
where
    Nested: IncludeSet,
{
    /// The marker type carrying `Nested` as its nested set.
    type Entry: RelationMarker;
}

/// Something that can be passed to `include`, [`Relation::then`],
/// or [`IncludeSpec::and`]: a plain [`Relation`] descriptor, or
/// an [`IncludeSpec`] carrying nested relations of its target.
///
/// Sealed and implemented for both forms only — a forged
/// implementation could record an include-set entry whose type
/// lies about the loaded slot shape, so users cannot implement
/// it. It exists so `include` accepts either form with one
/// signature.
pub trait IncludeArg<Source: Model>: sealed::Sealed {
    /// The model the relation loads.
    type Target: Model + 'static;
    /// The include-set entry recorded for this argument: the
    /// relation marker, carrying its nested set when nested.
    type Entry: RelationMarker;

    /// Consumes the argument into its type-erased loader.
    /// Generated-code plumbing; not called by users.
    #[doc(hidden)]
    fn into_loader(self) -> Box<dyn RelationLoader<Source>>;
}

impl<Source, Target, Marker> IncludeArg<Source> for Relation<Source, Target, Marker>
where
    Source: Model,
    Target: Model + 'static,
    Marker: RelationMarker,
{
    type Target = Target;
    type Entry = Marker;

    fn into_loader(self) -> Box<dyn RelationLoader<Source>> {
        Box::new(GenericLoader::<Target, ()>::from_descriptor(
            self.meta(),
            Marker::META,
            Vec::new(),
        ))
    }
}

impl<Source, Target, Marker, Nested> IncludeArg<Source>
    for IncludeSpec<Source, Target, Marker, Nested>
where
    Source: Model,
    Target: Model + 'static,
    Marker: IncludeMarker<Nested>,
    Nested: IncludeSet + 'static,
{
    type Target = Target;
    type Entry = <Marker as IncludeMarker<Nested>>::Entry;

    fn into_loader(self) -> Box<dyn RelationLoader<Source>> {
        Box::new(GenericLoader::<Target, Nested>::from_descriptor(
            self.meta,
            <Marker as IncludeMarker<Nested>>::Entry::META,
            self.nested,
        ))
    }
}

/// A relation plus the nested relations to eager-load on its
/// target rows, built by [`Relation::then`] and extended with
/// [`IncludeSpec::and`]. Pass it to `include` exactly like a
/// plain descriptor.
///
/// `Marker` is the relation's generated marker type and `Nested`
/// the nested include set (a tuple of the nested relations'
/// markers, themselves possibly carrying deeper sets). Users
/// rarely name this type; it appears in signatures that accept
/// or return a spec.
pub struct IncludeSpec<Source, Target, Marker, Nested> {
    meta: RelationMeta,
    nested: Vec<Box<dyn RelationLoader<Target>>>,
    // Covariant phantoms, split to stay under type-complexity.
    models: PhantomData<fn() -> (Source, Target)>,
    marker: PhantomData<fn() -> (Marker, Nested)>,
}

impl<Source, Target, Marker, Nested> IncludeSpec<Source, Target, Marker, Nested> {
    /// The relation's metadata.
    #[must_use]
    pub const fn meta(&self) -> RelationMeta {
        self.meta
    }

    /// Relation name (`"posts"`).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.meta.name
    }

    /// Number of nested relations loaded on each target row.
    #[must_use]
    pub fn nested_count(&self) -> usize {
        self.nested.len()
    }

    /// Adds another nested relation of the same target (a
    /// sibling of the ones already nested), e.g.
    /// `User::POSTS.then(Post::COMMENTS).and(Post::EDITOR)`
    /// loads each post's comments and editor. For a deeper
    /// level, nest inside the argument instead:
    /// `User::POSTS.then(Post::COMMENTS.then(Comment::AUTHOR))`.
    ///
    /// Adding the same nested relation twice is unsupported:
    /// its accessor becomes ambiguous (compile error) and
    /// fetching returns `Error::InvalidQuery` before any query
    /// runs.
    #[must_use]
    pub fn and<Arg>(
        mut self,
        nested: Arg,
    ) -> IncludeSpec<Source, Target, Marker, <Nested as AppendInclude<Arg::Entry>>::Output>
    where
        Target: Model,
        Arg: IncludeArg<Target>,
        Nested: AppendInclude<Arg::Entry>,
        Marker: IncludeMarker<<Nested as AppendInclude<Arg::Entry>>::Output>,
    {
        self.nested.push(nested.into_loader());
        IncludeSpec {
            meta: self.meta,
            nested: self.nested,
            models: PhantomData,
            marker: PhantomData,
        }
    }
}

impl<Source, Target, Marker, Nested> Clone for IncludeSpec<Source, Target, Marker, Nested> {
    fn clone(&self) -> Self {
        Self {
            meta: self.meta,
            nested: self
                .nested
                .iter()
                .map(|loader| loader.clone_loader())
                .collect(),
            models: PhantomData,
            marker: PhantomData,
        }
    }
}

/// Metadata and counts only, like `Relation`'s `Debug`.
impl<Source, Target, Marker, Nested> std::fmt::Debug
    for IncludeSpec<Source, Target, Marker, Nested>
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IncludeSpec")
            .field("meta", &self.meta)
            .field("nested", &self.nested.len())
            .finish()
    }
}

impl<Source, Target, Marker> Relation<Source, Target, Marker> {
    /// Builds a nested include spec: eager-load this relation
    /// and, on each loaded target row, the `nested` relation
    /// (itself possibly a spec, for deeper levels).
    ///
    /// ```ignore
    /// User::query()
    ///     .include(User::POSTS.then(Post::COMMENTS))
    ///     .fetch_all(&db)
    ///     .await?;
    /// // user.posts(): &[Loaded<Post, (PostComments,)>]
    /// ```
    ///
    /// One batched query per relation in the tree, over every
    /// row at the level above; an empty intermediate level runs
    /// no deeper query. Add sibling nested relations with
    /// [`IncludeSpec::and`]. Only generated descriptors can
    /// nest: descriptors are derive-only, and the marker must
    /// have a nested form.
    #[must_use]
    pub fn then<Arg>(self, nested: Arg) -> IncludeSpec<Source, Target, Marker, (Arg::Entry,)>
    where
        Target: Model,
        Arg: IncludeArg<Target>,
        Marker: RelationMarker + IncludeMarker<(Arg::Entry,)>,
    {
        IncludeSpec {
            meta: self.meta(),
            nested: vec![nested.into_loader()],
            models: PhantomData,
            marker: PhantomData,
        }
    }
}

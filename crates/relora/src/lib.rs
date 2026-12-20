//! Relora: an async-first Rust ORM for Postgres.
//!
//! Relora is a thin, SQL-shaped, type-safe ORM: plain structs, a typed
//! query builder as the foundation, and Active Record convenience for
//! simple CRUD. Models are defined once with `#[derive(Model)]`:
//!
//! ```
//! use relora::Model;
//!
//! #[derive(Model)]
//! #[relora(table = "users")]
//! pub struct User {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     #[relora(unique)]
//!     pub email: String,
//!     pub age: i32,
//! }
//!
//! // The builder renders value-free SQL without a database:
//! let sql = User::query().filter(User::AGE.gt(18)).to_sql().unwrap();
//! assert!(sql.contains("WHERE"));
//! ```
//!
//! With the default `postgres` feature, `Database` connects the
//! pool and the same model code runs against it — insert, typed
//! queries, finders, and closure transactions. The end-to-end
//! example lives on the `postgres` module.

//! Composite primary keys are not supported in v1:
//!
//! ```compile_fail
//! use relora::Model;
//!
//! #[derive(Model)]
//! struct Membership {
//!     #[relora(primary_key)]
//!     user_id: i64,
//!     #[relora(primary_key)]
//!     group_id: i64,
//! }
//! ```
//!
//! # Relations
//!
//! Relations are declared on the struct, never as fields — the
//! struct holds columns only. Each declaration generates a typed
//! descriptor constant (`User::POSTS`), a marker type
//! (`UserPosts`), a `Model::RELATIONS` entry, a lazy accessor
//! method (`user.posts(&db).await`), and an eager accessor for
//! `include`-loaded rows (below).
//! `foreign_key` is always explicit, `local_key` defaults to
//! the primary-key column of the table it lives on, and `name`
//! defaults to the `snake_case` target name (pluralized for
//! `has_many`). Keys are database column names.
//!
//! ```
//! use relora::{Model, RelationKind};
//!
//! #[derive(Model)]
//! #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! #[relora(has_one(target = Profile, foreign_key = "user_id"))]
//! pub struct User {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//! }
//!
//! #[derive(Model)]
//! #[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
//! pub struct Post {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub author_id: i64,
//! }
//!
//! #[derive(Model)]
//! pub struct Profile {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub user_id: i64,
//! }
//!
//! assert_eq!(User::POSTS.kind(), RelationKind::HasMany);
//! assert_eq!(User::POSTS.target_table(), "posts");
//! assert_eq!(User::POSTS.foreign_key(), "author_id");
//! assert_eq!(User::POSTS.local_key(), "id");
//! assert_eq!(User::PROFILE.name(), "profile");
//! assert_eq!(Post::AUTHOR.local_key(), "id");
//! assert_eq!(User::RELATIONS.len(), 2);
//! assert_eq!(User::relation("posts"), Some(&User::POSTS.meta()));
//! ```
//!
//! ## Loading relations
//!
//! Lazy: one query per call, named after the relation.
//! `has_many` yields `Vec<Loaded<Post>>`; `has_one`/`belongs_to`
//! yield `Option<Loaded<T>>` (`None` for a null foreign key,
//! which runs no query, or no matching row; more than one
//! matching row is an error). Soft-deleted targets are excluded
//! and rows are ordered by target primary key.
//!
//! Eager: `include` batches one `IN` query per relation for the whole
//! parent set (never N+1; no query for an empty parent set) and returns
//! [`Loaded`] rows whose include set — a tuple of marker types — records
//! what was loaded. The accessor (`user.posts()`) comes from a generated
//! trait (`UserPostsRelation`) next to the model — import it at call
//! sites in other modules; it exists only for included relations, so
//! forgetting `include` is a compile error rather than a lazy query.
//! Nested includes recurse per level:
//! `include(User::POSTS.then(Post::COMMENTS))` loads comments for every
//! fetched post in one more batched query (an empty intermediate level
//! runs no deeper query), and `user.posts()` then yields
//! `&[Loaded<Post, (PostComments,)>]` so `post.comments()` exists — and
//! only then. Sibling nested relations chain with `.and(..)`
//! (`POSTS.then(COMMENTS).and(EDITOR)`); deeper levels nest in the
//! argument (`POSTS.then(COMMENTS.then(AUTHOR))`). Soft-deleted rows are
//! excluded and primary-key order holds at every level; self-relations
//! nest to exactly the depth the spec's type fixes. Including the same
//! relation twice at one level (plain, nested, or both) is unsupported —
//! its accessor is ambiguous (compile error) and fetching returns
//! `Error::InvalidQuery` before any query runs (the parent query
//! included, at any depth, even when no parent would match); merge
//! with `.and(..)` instead. At most eight relations per level (depth is
//! unbounded by the library); per-relation ordering/limits/filters,
//! relation counts, and including soft-deleted targets are deferred —
//! ordering is target primary key ascending. Marker and trait types are
//! generated next to the model (`UserPosts`, `UserPostsRelation`); if
//! one collides with a type you defined, rename the relation.
//!
//! ```no_run
//! # #[cfg(feature = "postgres")]
//! # async fn run(db: &relora::Database) -> relora::Result<()> {
//! use relora::Model;
//! # #[derive(Model)]
//! # #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! # #[relora(has_one(target = Profile, foreign_key = "user_id"))]
//! # pub struct User { #[relora(primary_key, generated)] pub id: i64 }
//! # #[derive(Model)]
//! # #[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
//! # #[relora(has_many(name = "comments", target = Comment, foreign_key = "post_id"))]
//! # pub struct Post { #[relora(primary_key, generated)] pub id: i64, pub author_id: i64 }
//! # #[derive(Model)]
//! # pub struct Comment { #[relora(primary_key, generated)] pub id: i64, pub post_id: i64 }
//! # #[derive(Model)]
//! # pub struct Profile { #[relora(primary_key, generated)] pub id: i64, pub user_id: i64 }
//!
//! // Eager, nested: three queries total, however many users.
//! let users = User::query()
//!     .include(User::POSTS.then(Post::COMMENTS))
//!     .include(User::PROFILE)
//!     .fetch_all(db)
//!     .await?;
//! for user in &users {
//!     let comments: usize = user.posts().iter().map(|p| p.comments().len()).sum();
//!     println!("{} posts, {comments} comments", user.posts().len());
//!     if let Some(profile) = user.profile() {
//!         println!("profile {}", profile.id);
//!     }
//! }
//!
//! // Lazy: one query for this one user.
//! let posts = users[0].model().posts(db).await?;
//! println!("{} posts lazily", posts.len());
//! # Ok(())
//! # }
//! ```
//!
//! Calling an accessor that was not included does not compile,
//! even with the trait imported:
//!
//! ```compile_fail
//! use relora::{Loaded, Model};
//!
//! #[derive(Model)]
//! #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! #[relora(has_one(target = Profile, foreign_key = "user_id"))]
//! pub struct User {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//! }
//!
//! #[derive(Model)]
//! pub struct Post {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub author_id: i64,
//! }
//!
//! #[derive(Model)]
//! pub struct Profile {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub user_id: i64,
//! }
//!
//! fn check(user: &Loaded<User, (UserPosts,)>) {
//!     let _ = user.posts(); // included: fine
//!     let _ = user.profile(); // not included: compile error
//! }
//! ```
//!
//! ```compile_fail
//! use relora::{Loaded, Model};
//!
//! #[derive(Model)]
//! #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! pub struct User {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//! }
//!
//! #[derive(Model)]
//! pub struct Post {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub author_id: i64,
//! }
//!
//! fn check(user: &Loaded<User>) {
//!     let _ = user.posts(); // nothing included: compile error
//! }
//! ```

//! The same holds one level down: `post.comments()` exists only
//! when comments were nested-included, and including a relation
//! twice (here plain and nested) makes its accessor ambiguous:
//!
//! ```compile_fail
//! use relora::{Loaded, Model};
//! # #[derive(Model)]
//! # #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! # pub struct User { #[relora(primary_key, generated)] pub id: i64 }
//! # #[derive(Model)]
//! # #[relora(has_many(name = "comments", target = Comment, foreign_key = "post_id"))]
//! # pub struct Post { #[relora(primary_key, generated)] pub id: i64, pub author_id: i64 }
//! # #[derive(Model)]
//! # pub struct Comment { #[relora(primary_key, generated)] pub id: i64, pub post_id: i64 }
//! fn check(user: &Loaded<User, (UserPosts,)>) {
//!     let _ = user.posts()[0].comments(); // not nested: compile error
//! }
//! ```
//!
//! ```compile_fail
//! use relora::{Loaded, Model};
//! # #[derive(Model)]
//! # #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! # pub struct User { #[relora(primary_key, generated)] pub id: i64 }
//! # #[derive(Model)]
//! # #[relora(has_many(name = "comments", target = Comment, foreign_key = "post_id"))]
//! # pub struct Post { #[relora(primary_key, generated)] pub id: i64, pub author_id: i64 }
//! # #[derive(Model)]
//! # pub struct Comment { #[relora(primary_key, generated)] pub id: i64, pub post_id: i64 }
//! fn check(user: &Loaded<User, (UserPosts<(PostComments,)>, UserPosts)>) {
//!     let _ = user.posts(); // included twice: ambiguous, compile error
//! }
//! ```
//!
//! Descriptors cannot be hand-built, an include set cannot be
//! forged by wrapping a row, and a ninth relation at one level
//! exceeds the include-set cap:
//!
//! ```compile_fail
//! use relora::{Model, Relation};
//! # #[derive(Model)]
//! # #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! # pub struct User { #[relora(primary_key)] pub id: i64 }
//! # #[derive(Model)]
//! # pub struct Post { #[relora(primary_key)] pub id: i64, pub author_id: i64 }
//! // No public constructor: descriptors come from the derive.
//! let _forged = Relation::<User, Post, UserPosts>::new(User::POSTS.meta());
//! ```
//!
//! ```compile_fail
//! use relora::core::{RelationKind, RelationMeta};
//! // Metadata is derive-only too (non-exhaustive, no public
//! // constructor).
//! let _meta = RelationMeta::new("posts", RelationKind::HasMany, "posts", "author_id", "id");
//! ```
//!
//! ```compile_fail
//! use relora::{Loaded, Model};
//! # #[derive(Model)]
//! # #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! # pub struct User { #[relora(primary_key)] pub id: i64 }
//! # #[derive(Model)]
//! # pub struct Post { #[relora(primary_key)] pub id: i64, pub author_id: i64 }
//! // Wrapping a row does not include anything: the claimed
//! // include set does not type-check.
//! let _loaded: Loaded<User, (UserPosts,)> = Loaded::new(User { id: 1 });
//! ```
//!
//! ```compile_fail
//! use relora::Model;
//! # #[derive(Model)]
//! # #[relora(has_many(name = "a1", target = Child, foreign_key = "a1"))]
//! # #[relora(has_many(name = "a2", target = Child, foreign_key = "a2"))]
//! # #[relora(has_many(name = "a3", target = Child, foreign_key = "a3"))]
//! # #[relora(has_many(name = "a4", target = Child, foreign_key = "a4"))]
//! # #[relora(has_many(name = "a5", target = Child, foreign_key = "a5"))]
//! # #[relora(has_many(name = "a6", target = Child, foreign_key = "a6"))]
//! # #[relora(has_many(name = "a7", target = Child, foreign_key = "a7"))]
//! # #[relora(has_many(name = "a8", target = Child, foreign_key = "a8"))]
//! # #[relora(has_many(name = "a9", target = Child, foreign_key = "a9"))]
//! # pub struct Parent { #[relora(primary_key)] pub id: i64 }
//! # #[derive(Model)]
//! # pub struct Child {
//! #     #[relora(primary_key)] pub id: i64,
//! #     pub a1: i64, pub a2: i64, pub a3: i64, pub a4: i64, pub a5: i64,
//! #     pub a6: i64, pub a7: i64, pub a8: i64, pub a9: i64,
//! # }
//! // Eight includes are the cap; the ninth does not compile.
//! let _query = Parent::query()
//!     .include(Parent::A1).include(Parent::A2).include(Parent::A3)
//!     .include(Parent::A4).include(Parent::A5).include(Parent::A6)
//!     .include(Parent::A7).include(Parent::A8).include(Parent::A9);
//! ```
//!
//! A relation on a field is a compile error (no relation
//! fields), as is a missing `foreign_key`:
//!
//! ```compile_fail
//! use relora::Model;
//!
//! #[derive(Model)]
//! pub struct User {
//!     #[relora(primary_key)]
//!     pub id: i64,
//!     #[relora(has_many(target = Post, foreign_key = "author_id"))]
//!     pub posts: Vec<Post>,
//! }
//! # pub struct Post;
//! ```
//!
//! ```compile_fail
//! use relora::Model;
//!
//! #[derive(Model)]
//! #[relora(has_many(target = Post))]
//! pub struct User {
//!     #[relora(primary_key)]
//!     pub id: i64,
//! }
//! # pub struct Post;
//! ```
//!
//! The target-side key column is checked against the target
//! model's metadata at compile time, so a typo'd `foreign_key`
//! fails the build rather than the first query:
//!
//! ```compile_fail
//! use relora::Model;
//!
//! #[derive(Model)]
//! #[relora(has_many(target = Post, foreign_key = "writer_id"))]
//! pub struct User {
//!     #[relora(primary_key)]
//!     pub id: i64,
//! }
//!
//! #[derive(Model)]
//! pub struct Post {
//!     #[relora(primary_key)]
//!     pub id: i64,
//!     pub author_id: i64,
//! }
//! ```
//!
//! # Testing
//!
//! There is no mock database. The separate `relora-test` crate
//! (add it under `[dev-dependencies]`) provides schema-isolated
//! test databases with migrations, rollback/truncate isolation,
//! factories, and query-count assertions against a real Postgres.
//!
//! # Status
//!
//! Early development. Migrations, the model derive, the typed
//! query builder (filters, locking, offset and keyset pagination),
//! Active Record CRUD with soft-delete and optimistic locking,
//! bulk insert/upsert, the Postgres driver, and `relora-test` are
//! implemented (Phase 2), as are relation declarations, lazy
//! accessors, and `include` eager loading including nested
//! includes (Phase 3, in
//! progress). Do not use in production yet.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

/// Re-export of the `Model` derive macro.
pub use relora_macros::Model;

/// Re-export of the `TextEnum` derive macro for enums stored as text.
pub use relora_macros::TextEnum;

/// Re-export of [jiff](https://docs.rs/jiff): [`jiff::Timestamp`]
/// is the `TIMESTAMPTZ` field type, [`jiff::civil::Date`] maps
/// to `DATE`, [`jiff::civil::Time`] to `TIME`.
pub use relora_core::jiff;

/// Core types re-exported from `relora-core` (generated code
/// refers to `::relora::core::...`).
pub mod core {
    pub use relora_core::*;
}

/// The typed Relora error.
pub use relora_core::Error;

/// Result type for Relora operations.
pub use relora_core::Result;

/// Runtime value type exchanged with backends.
pub use relora_core::Value;

/// Executor trait implemented by `Database` and `Transaction`;
/// its methods take [`Sql`] — a bare `&str` never executes.
pub use relora_core::Executor;

/// SQL cleared for execution through [`Executor`].
pub use relora_core::Sql;

/// Whether an [`Sql`] was Relora-generated or caller-asserted.
pub use relora_core::SqlProvenance;

/// Assertion that a raw SQL string contains no untrusted
/// interpolation; required for `raw_*` methods.
pub use relora_core::AssertSqlSafe;

/// Element type tag carried by typed array values.
pub use relora_core::ArrayElementType;

/// Typed query builder returned by `Model::query()`.
pub use relora_core::Query;

/// Typed relation descriptor per declaration (`User::POSTS`).
pub use relora_core::Relation;

/// Cardinality/direction of a declared relation.
pub use relora_core::RelationKind;

/// Static metadata for one declared relation; see
/// `Model::RELATIONS`.
pub use relora_core::RelationMeta;

/// A model row plus its eager-loaded relations (`include`).
pub use relora_core::Loaded;

/// Query builder with eager-loaded relations (`Query::include`).
pub use relora_core::IncludeQuery;

/// A relation plus nested relations of its target, built by
/// `Relation::then` and passed to `include`.
pub use relora_core::IncludeSpec;

/// What `include`/`then`/`and` accept; implemented by Relora.
pub use relora_core::IncludeArg;

/// How a generated marker records its nested set (derive impl).
pub use relora_core::IncludeMarker;

/// A generated relation marker: its metadata and loaded slot
/// shape (derive impl; manual impls are unsupported and
/// validated at load).
pub use relora_core::RelationMarker;

/// The set of relations included with a [`Loaded`] row
/// (sealed; tuple of markers, up to eight per level).
pub use relora_core::IncludeSet;

/// Proof an include set contains a marker (sealed; generated
/// accessors bound on it).
pub use relora_core::Includes;

/// Appending a marker to an include set (sealed; `include`
/// chaining).
pub use relora_core::AppendInclude;

/// Peano zero for [`Includes`] indices (generated-code
/// plumbing).
pub use relora_core::IncludeZero;

/// Peano successor for [`Includes`] indices (generated-code
/// plumbing).
pub use relora_core::IncludeSucc;

/// One page of offset-paginated results.
pub use relora_core::Page;

/// One page of keyset-paginated results.
pub use relora_core::CursorPage;

/// Active Record CRUD, blanket-implemented for every model;
/// import only for generic code (inherent methods are generated).
pub use relora_core::ActiveRecord;

/// Upsert builder returned by `insert_on_conflict`.
pub use relora_core::Upsert;

/// Text-enum trait from `#[derive(TextEnum)]` (same name).
pub use relora_core::TextEnum;

/// Model trait from `#[derive(Model)]` (same name; one
/// `use relora::Model;` brings in both).
pub use relora_core::Model;

/// Migration runner re-exported from `relora-migrate`.
pub mod migrate {
    pub use relora_migrate::*;
}

/// Embeds paired migration files from a directory at compile time.
/// See `relora_migrate::migrations!`.
#[macro_export]
macro_rules! migrations {
    ($dir:literal) => {
        $crate::macros::migrations!($dir, ::relora::migrate)
    };
}

/// Proc-macro re-exports used by [`migrations!`].
#[doc(hidden)]
pub mod macros {
    pub use relora_macros::migrations;
}

/// Postgres driver re-export (default `postgres` feature).
/// End to end — derive, connect, insert, query, transact:
///
/// ```no_run
/// use relora::{Database, Model};
///
/// #[derive(Model)]
/// #[relora(table = "users")]
/// pub struct User {
///     #[relora(primary_key, generated)]
///     pub id: i64,
///     #[relora(unique)]
///     pub email: String,
///     pub age: i32,
/// }
///
/// # async fn run() -> relora::Result<()> {
/// let db = Database::connect("postgres://localhost/app").await?;
///
/// // Insert (generated `NewUser`; generated/managed columns omitted):
/// let ada = User::insert(&db, NewUser {
///     email: "ada@example.com".to_owned(),
///     age: 36,
/// }).await?;
///
/// // Typed query builder + generated unique finder:
/// let adults = User::query()
///     .filter(User::AGE.ge(18))
///     .order_by(User::EMAIL.asc())
///     .fetch_all(&db)
///     .await?;
/// let same = User::find_by_email(&db, "ada@example.com").await?;
/// assert_eq!(same.map(|user| user.id), Some(ada.id));
/// assert!(!adults.is_empty());
///
/// // Transaction: commits on `Ok`, rolls back on `Err`. The same
/// // model code takes `tx` exactly as it takes `&db`.
/// db.transaction(async |tx| {
///     User::insert(tx, NewUser {
///         email: "grace@example.com".to_owned(),
///         age: 85,
///     }).await?;
///     Ok(())
/// }).await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "postgres")]
pub mod postgres {
    pub use relora_postgres::*;
}

/// Postgres connection pool (default `postgres` feature).
#[cfg(feature = "postgres")]
pub use relora_postgres::Database;

/// Postgres transaction (default `postgres` feature).
#[cfg(feature = "postgres")]
pub use relora_postgres::Transaction;

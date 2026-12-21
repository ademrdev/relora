//! Relora: an async-first Rust ORM for Postgres and SQLite.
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
//! example lives on the `postgres` module. The `sqlite` feature
//! (additive, or alone via
//! `--no-default-features --features sqlite`, which compiles no
//! Postgres driver) exposes the same API over SQLite in the
//! `sqlite` module; dialect differences are documented there
//! and in `relora-sqlite`.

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
//! # Guides
//!
//! - Relations, lazy accessors, and `include` eager loading
//!   (including nested includes): see
//!   [`guides::relations`].
//! - Typed aggregates and `group_by`/`HAVING`: see
//!   [`guides::aggregates`].
//! - Typed inner/left joins (one per query): see
//!   [`guides::joins`].
//! - Schema-drift checking (`relora check` manifest
//!   workflow): see [`guides::schema_check`].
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
//! Version 0.1.0, early development. Implemented: migrations; the model
//! derive; the typed query builder (filters, locking, offset
//! and keyset pagination); Active Record CRUD with soft-delete
//! and optimistic locking; bulk insert/upsert; the Postgres
//! driver and `relora-test` (Phase 2); relation declarations,
//! lazy accessors, and `include` eager loading including
//! nested includes (Phase 3); and transaction polish
//! (bounded whole-transaction retry on serialization
//! failure/deadlock, per-transaction statement timeout),
//! typed aggregates with `group_by`/`HAVING`, typed
//! inner/left joins (one per query), schema-drift checking
//! (`relora check`), and streaming fetch (`fetch_stream`)
//! (Phase 4); and the SQLite backend with migrations and
//! test support (Phase 5). Deferred items are listed in each guide above
//! and in the README. Do not use in production yet.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

/// Domain guides (documentation only; no items). Kept in
/// separate modules so this facade stays within the
/// workspace file-size standard; their examples are doctests.
pub mod guides {
    /// Typed aggregates and `group_by`/`HAVING`.
    pub mod aggregates;
    /// Typed inner/left joins.
    pub mod joins;
    /// Relations, lazy accessors, and `include` eager loading.
    pub mod relations;
    /// Schema-drift checking (`relora check`).
    pub mod schema_check;
}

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

/// SQL dialect an executor speaks (`Postgres` / `Sqlite`);
/// builders render generated SQL for the executor's dialect.
pub use relora_core::Dialect;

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

/// Row stream returned by `Query::fetch_stream`:
/// `Stream<Item = Result<M>>`, boxed and `Send`.
pub use relora_core::ModelStream;

/// The `futures-core` `Stream` trait [`ModelStream`]
/// implements, re-exported so callers need no direct
/// `futures-core` dependency to name it.
pub use relora_core::Stream;

/// Owned SQL cleared for execution; the streaming form of
/// [`Sql`], taken by `Executor::stream_models`.
pub use relora_core::OwnedSql;

/// A typed aggregate expression from a column constant
/// (`User::AGE.sum()`), for `Query::aggregate`, grouped
/// aggregates, and `HAVING` comparisons.
pub use relora_core::Aggregate;

/// Ungrouped aggregate query (`Query::aggregate(...)`).
pub use relora_core::AggregateQuery;

/// `GROUP BY` builder (`Query::group_by(...)`).
pub use relora_core::GroupedQuery;

/// Grouped aggregate query ready to fetch
/// (`GroupedQuery::aggregate(...)`).
pub use relora_core::GroupedAggregateQuery;

/// One `HAVING` comparison (`count().gt(2)`).
pub use relora_core::Having;

/// Column types that can be summed/averaged (`i16`..`f64`,
/// nullable included).
pub use relora_core::Numeric;

/// Column types with `min`/`max` (orderable scalars, text
/// enums, nullable included).
pub use relora_core::MinMax;

/// Column types usable as a `group_by` key.
pub use relora_core::GroupKey;

/// `COUNT(*)` aggregate expression; the model is inferred from
/// the query it is passed to.
pub use relora_core::count;

/// Inner join builder (`Query::inner_join` /
/// `Query::inner_join_on`); fetches `(M, N)` pairs.
pub use relora_core::InnerJoinQuery;

/// Left join builder (`Query::left_join` /
/// `Query::left_join_on`); fetches `(M, Option<N>)` pairs.
pub use relora_core::LeftJoinQuery;

/// An explicit typed join equality from `Column::eq_column`,
/// for `inner_join_on` / `left_join_on`.
pub use relora_core::JoinOn;

/// Which join a query performs (inner or left).
pub use relora_core::JoinKind;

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

/// Expected schema for `relora check`, built from model
/// metadata and serialized as JSON; see `core::schema`.
pub use relora_core::SchemaManifest;

/// Collects models into a [`SchemaManifest`].
pub use relora_core::SchemaManifestBuilder;

/// One expected table in a [`SchemaManifest`].
pub use relora_core::ManifestTable;

/// One expected column in a [`ManifestTable`].
pub use relora_core::ManifestColumn;

/// Builds a one-table [`SchemaManifest`] from one model
/// (validated; returns `Result`).
pub use relora_core::schema_manifest;

/// Result of a schema-drift check; see `core::schema`.
pub use relora_core::DriftReport;

/// One schema-drift finding.
pub use relora_core::DriftFinding;

/// What kind of schema drift a finding reports.
pub use relora_core::DriftKind;

/// Severity of a schema-drift finding.
pub use relora_core::DriftSeverity;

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

/// Checks a [`SchemaManifest`] against a live Postgres schema
/// (default `postgres` feature); the library form of
/// `relora check`.
#[cfg(feature = "postgres")]
pub use relora_postgres::check_schema;

/// Introspects one Postgres schema (default `postgres`
/// feature).
#[cfg(feature = "postgres")]
pub use relora_postgres::introspect_schema;

/// SQLite driver re-export (`sqlite` feature, additive; the
/// default backend remains Postgres). The same models run
/// against it:
///
/// ```no_run
/// # #[cfg(feature = "sqlite")]
/// # async fn run() -> relora::Result<()> {
/// let db = relora::sqlite::Database::in_memory().await?;
/// # Ok(())
/// # }
/// ```
#[cfg(feature = "sqlite")]
pub mod sqlite {
    pub use relora_sqlite::*;
}

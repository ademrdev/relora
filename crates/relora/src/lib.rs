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
//! implemented (Phase 2). Relations/eager loading are next. Do not
//! use in production yet.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

/// Re-export of the `Model` derive macro.
pub use relora_macros::Model;

/// Re-export of the `TextEnum` derive macro for enums stored as text.
pub use relora_macros::TextEnum;

/// Core types re-exported from `relora-core`.
///
/// Generated derive code refers to `::relora::core::...`, so users
/// need no direct `relora-core` dependency.
pub mod core {
    pub use relora_core::*;
}

/// The typed Relora error.
pub use relora_core::Error;

/// Result type for Relora operations.
pub use relora_core::Result;

/// Runtime value type exchanged with backends.
pub use relora_core::Value;

/// Executor trait implemented by `Database` and `Transaction`.
/// Its methods take [`Sql`], obtainable only from generated SQL
/// or an [`AssertSqlSafe`] conversion — a bare `&str` never
/// executes.
pub use relora_core::Executor;

/// SQL cleared for execution through [`Executor`]; see
/// [`AssertSqlSafe`] for the raw-SQL assertion.
pub use relora_core::Sql;

/// Whether an [`Sql`] was Relora-generated or caller-asserted;
/// restricted executors (rollback mode) reject asserted SQL.
pub use relora_core::SqlProvenance;

/// Assertion that a raw SQL string contains no untrusted
/// interpolation; required for `raw_*` methods and for converting
/// hand-written SQL into [`Sql`].
pub use relora_core::AssertSqlSafe;

/// Element type tag carried by typed array values.
pub use relora_core::ArrayElementType;

/// Typed query builder returned by `Model::query()`.
pub use relora_core::Query;

/// One page of offset-paginated results.
pub use relora_core::Page;

/// One page of keyset-paginated results.
pub use relora_core::CursorPage;

/// Active Record CRUD, blanket-implemented for every model. The
/// derive also generates inherent forwarding methods, so importing
/// this trait is only needed for generic code.
pub use relora_core::ActiveRecord;

/// Upsert builder returned by `insert_on_conflict`.
pub use relora_core::Upsert;

/// Text-enum trait implemented by `#[derive(TextEnum)]`; shares its
/// name with the derive macro above.
pub use relora_core::TextEnum;

/// Model trait implemented by `#[derive(Model)]`.
///
/// Shares its name with the derive macro re-exported above; the two
/// coexist in the type and macro namespaces, so one
/// `use relora::Model;` brings in both.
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

/// Postgres driver re-export (enabled by the default `postgres`
/// feature).
///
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

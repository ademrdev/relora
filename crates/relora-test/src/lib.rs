//! Test support for Relora: real-database tests without the pain.
//!
//! Relora intentionally provides no mock database. Instead,
//! each test gets an isolated real database: `TestDb`
//! (`postgres` feature) creates an isolated schema in a real
//! Postgres, and `SqliteTestDb` (`sqlite` feature) creates a
//! guarded temporary SQLite file; both apply migrations or
//! raw DDL on setup and clean up explicitly. [`Factory`]
//! builds and inserts valid rows from a sequence number, and
//! [`RecordingExecutor`] captures SQL for query-count
//! assertions. Rollback and truncate isolation modes cover
//! shared-schema Postgres setups. Both backend features are
//! on by default; a SQLite-only build
//! (`--no-default-features --features sqlite`) compiles no
//! Postgres driver, and vice versa.
//!
//! Postgres setup refuses to connect unless the database name
//! has a `test` token (a segment equal to `test`, starting
//! with `test_`, or ending with `_test` —
//! `latest_production` is refused), or
//! `TestDbBuilder::allow_unsafe` is called explicitly, so a
//! stray production URL fails fast instead of being
//! truncated. Each test schema is the pool's whole
//! `search_path` (no `public` fallback). Truncate and cleanup
//! refuse partition/inheritance trees crossing the schema
//! boundary and existing external dependents; see
//! `TestDb::cleanup` for the exact guarantee and its
//! concurrent-DDL caveat for sequences/types/functions, which
//! Postgres cannot lock. SQLite setup has the analogous file
//! guard: the file name must carry a `test` token, setup
//! reserves the file exclusively (no symlink following), and
//! cleanup deletes only the file setup created; see
//! `SqliteTestDb::cleanup`.
//!
//! # Example
//!
//! ```no_run
//! use relora_core::ActiveRecord as _;
//! use relora_macros::Model;
//! use relora_test::{Factory, Sequence, unique_email};
//!
//! #[derive(Debug, Model)]
//! #[relora(table = "users", crate = "relora_core")]
//! pub struct User {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     #[relora(unique)]
//!     pub email: String,
//! }
//!
//! impl Factory for User {
//!     fn build(seq: u64) -> NewUser {
//!         NewUser { email: unique_email(seq) }
//!     }
//! }
//!
//! # async fn run<E: relora_core::Executor>(db: &E) -> relora_core::Result<()> {
//! let seq = Sequence::global();
//! let user = User::create(db, seq.next()).await?;
//! let found = User::find(db, user.id).await?;
//! assert_eq!(found.map(|u| u.email), Some(user.email));
//! # Ok(())
//! # }
//! ```
//!
//! With migrations instead of DDL, pass a
//! `relora_migrate::Migrator` (embedded or from a directory)
//! to the builder's `setup_with_migrations`. The Postgres URL
//! comes from `RELORA_TEST_DATABASE_URL` only (never
//! `DATABASE_URL`), unless `TestDbBuilder::url` is given.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

#[cfg(feature = "postgres")]
mod builder;
mod error;
mod factory;
mod recording;
#[cfg(feature = "sqlite")]
mod sqlite;
#[cfg(feature = "postgres")]
mod test_db;

#[cfg(feature = "postgres")]
pub use builder::TestDbBuilder;
pub use error::{Error, Result};
pub use factory::{Factory, Sequence, unique_email, unique_name, unique_suffix};
pub use recording::RecordingExecutor;
#[cfg(feature = "sqlite")]
pub use sqlite::{SqliteTestDb, SqliteTestDbBuilder};
#[cfg(feature = "postgres")]
pub use test_db::{Rollback, TestDb};

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

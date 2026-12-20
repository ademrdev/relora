//! Test support for Relora: real-Postgres tests without the pain.
//!
//! Relora intentionally provides no mock database. Instead,
//! [`TestDb`] gives each test an isolated schema in a real
//! Postgres (created on setup, dropped on cleanup), with
//! migrations or raw DDL applied inside it; [`Factory`] builds and
//! inserts valid rows from a sequence number; and
//! [`RecordingExecutor`] captures SQL for query-count assertions.
//! Rollback and truncate isolation modes cover shared-schema
//! setups.
//!
//! Setup refuses to connect unless the database name has a
//! `test` token (a segment equal to `test`, starting with
//! `test_`, or ending with `_test` — `latest_production` is
//! refused), or [`TestDbBuilder::allow_unsafe`] is called
//! explicitly, so a stray production URL fails fast instead of
//! being truncated. Each test schema is the pool's whole
//! `search_path` (no `public` fallback). Truncate and cleanup
//! refuse partition/inheritance trees crossing the schema
//! boundary and existing external dependents; see
//! [`TestDb::cleanup`] for the exact guarantee and its
//! concurrent-DDL caveat for sequences/types/functions, which
//! Postgres cannot lock.
//!
//! # Example
//!
//! ```no_run
//! use relora_core::ActiveRecord as _;
//! use relora_macros::Model;
//! use relora_test::{Factory, Sequence, TestDb, unique_email};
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
//! # async fn run() -> relora_test::Result<()> {
//! let test_db = TestDb::builder()
//!     .setup_with_ddl(&[
//!         "CREATE TABLE users (id BIGINT GENERATED ALWAYS AS IDENTITY \
//!          PRIMARY KEY, email TEXT NOT NULL UNIQUE)",
//!     ])
//!     .await?;
//!
//! let seq = Sequence::global();
//! let user = User::create(&test_db, seq.next()).await?;
//! let found = User::find(&test_db, user.id).await?;
//! assert_eq!(found.map(|u| u.email), Some(user.email));
//!
//! // Query-count assertion (N+1 guard):
//! let recording = test_db.recording();
//! let _ = User::find(&recording, user.id).await?;
//! recording.assert_query_count(1);
//!
//! test_db.cleanup().await
//! # }
//! ```
//!
//! With migrations instead of DDL, pass a
//! `relora_migrate::Migrator` (embedded or from a directory) to
//! [`TestDbBuilder::setup_with_migrations`]. The URL comes from
//! `RELORA_TEST_DATABASE_URL` only (never `DATABASE_URL`), unless
//! [`TestDbBuilder::url`] is given.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod builder;
mod error;
mod factory;
mod recording;
mod test_db;

pub use builder::TestDbBuilder;
pub use error::{Error, Result};
pub use factory::{Factory, Sequence, unique_email, unique_name, unique_suffix};
pub use recording::RecordingExecutor;
pub use test_db::{Rollback, TestDb};

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

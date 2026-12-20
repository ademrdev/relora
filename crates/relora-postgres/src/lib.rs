//! Postgres driver for Relora, built on sqlx.
//!
//! [`Database`] is a connection pool; [`Transaction`] is a single
//! connection in a transaction. Both implement
//! [`relora_core::Executor`], so query code is identical inside and
//! outside transactions. Values cross the boundary as
//! [`relora_core::Value`]; errors are mapped to the typed, sanitized
//! [`relora_core::Error`] (constraint metadata and SQLSTATE only,
//! never data values).
//!
//! Raw SQL is available through `raw_*` methods gated by
//! [`relora_core::AssertSqlSafe`]; parameters are always bound.
//! The [`relora_core::Executor`] trait methods take
//! [`relora_core::Sql`], obtainable only from generated SQL or an
//! `AssertSqlSafe` conversion, so a bare `&str` never executes.
//!
//! Column types: timestamps must be `TIMESTAMPTZ` and JSON must
//! be `JSONB` — naive `TIMESTAMP` and plain `JSON` are decode
//! errors. Arrays carry their element type, so empty and
//! all-NULL arrays bind as the correct Postgres array type.
//!
//! Committing consumes the transaction, so use-after-commit is a
//! compile error:
//!
//! ```compile_fail
//! async fn misuse(tx: relora_postgres::Transaction) -> relora_core::Result<()> {
//!     tx.commit().await?;
//!     tx.rollback().await
//! }
//! ```
//!
//! ```compile_fail
//! async fn misuse(tx: relora_postgres::Transaction) -> relora_core::Result<()> {
//!     tx.commit().await?;
//!     tx.raw_execute(
//!         relora_core::AssertSqlSafe("SELECT 1"),
//!         vec![],
//!     )
//!     .await?;
//!     Ok(())
//! }
//! ```
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod database;
mod decode;
mod error_map;
mod execute;
mod transaction;

pub use database::{Database, DatabaseOptions};
pub use transaction::{IsolationLevel, Transaction, TxOptions};

/// Re-exported sqlx pool type for bring-your-own-pool interop.
pub use sqlx::postgres::PgPool;

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

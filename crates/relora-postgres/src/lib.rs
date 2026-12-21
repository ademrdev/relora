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
//! Every statement sent to Postgres carries a trailing
//! `/*relora:params=...*/` parameter-type signature comment
//! (types only, never values): sqlx caches prepared statements
//! per connection by SQL text alone, so without it the same SQL
//! bound first with an `i64` and then with an `i32` parameter
//! would reuse the wrong statement and fail (SQLSTATE `08P01`).
//! The signature is visible in server-side statement text such
//! as `pg_stat_activity`.
//!
//! Column types: timestamps must be `TIMESTAMPTZ`
//! ([`jiff::Timestamp`]), dates `DATE` ([`jiff::civil::Date`]),
//! times `TIME` ([`jiff::civil::Time`]), and JSON must be
//! `JSONB` — naive `TIMESTAMP` and plain `JSON` are decode
//! errors. Arrays carry their element type, so empty and
//! all-NULL arrays bind as the correct Postgres array type.
//! The pinned sqlx has no jiff support, so this crate carries a
//! thin conversion layer for those three types (Postgres binary
//! formats, microsecond precision with sub-microsecond
//! nanoseconds floored on bind; `infinity` timestamps/dates and
//! `24:00:00` times are decode errors with the sanitized detail
//! preserved, finite timestamps outside jiff's instant range
//! (`Timestamp::MIN` = `-009999-01-02T01:59:59Z` to
//! `Timestamp::MAX` = `9999-12-30T22:00:00.999999999Z`) are
//! decode errors too, and jiff values earlier than Postgres's
//! 4713 BC bound are encode errors before anything is sent).
//! JSONB numbers beyond `serde_json::Number`'s
//! `i64`/`u64`/`f64` representation (Postgres `jsonb` numbers
//! are arbitrary-precision `numeric`) round to `f64` on
//! decode/bind.
//!
//! Transactions: [`Database::transaction`] commits on `Ok` and
//! rolls back on `Err`; [`TxOptions`] sets isolation level,
//! read-only/deferrable, and a per-transaction `SET LOCAL
//! statement_timeout` (the pool-wide equivalent is
//! [`DatabaseOptions::statement_timeout`]); nesting is via
//! [`Transaction::savepoint`]. Serialization failures (40001)
//! and deadlocks (40P01) abort the whole transaction in
//! Postgres — [`Database::transaction_with_retry`] retries it
//! with bounded attempts and jittered exponential backoff.
//! Dropping/aborting a transaction future rolls back and leaves
//! the pool usable; cancelling mid-statement does not stop the
//! server-side statement, so that connection stays busy until
//! it ends (bound it with `statement_timeout`). Caught
//! mid-statement cancellation inside a transaction never
//! commits silently: commit rolls back with
//! `Error::UnknownOutcome` (or the drained actual error).
//! Only cancellation racing `COMMIT` itself may still have
//! committed (see [`Transaction`]).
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
mod retry;
mod schema_check;
mod stream;
mod temporal;
mod transaction;

pub use database::{Database, DatabaseOptions};
pub use retry::{MAX_RETRY_ATTEMPTS, MAX_RETRY_BACKOFF, RetryOptions};
pub use schema_check::{DEFAULT_SCHEMA, check_schema, introspect_schema};
pub use transaction::{IsolationLevel, Transaction, TxOptions};

/// Re-exported sqlx pool type for bring-your-own-pool interop.
pub use sqlx::postgres::PgPool;

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

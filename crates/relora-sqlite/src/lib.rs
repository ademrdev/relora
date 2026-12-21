//! SQLite driver for Relora, built on sqlx.
//!
//! [`Database`] is a connection pool; [`Transaction`] is a single
//! connection in a transaction. Both implement
//! [`relora_core::Executor`] with [`relora_core::Dialect::Sqlite`],
//! so the same model, builder, and Active Record code that runs
//! on Postgres runs here unchanged. Values cross the boundary as
//! [`relora_core::Value`]; errors are mapped to the typed,
//! sanitized [`relora_core::Error`] (constraint kind and SQLite
//! extended result code only, never data values).
//!
//! # Type mapping (storage classes)
//!
//! SQLite has five storage classes; Relora types map as:
//!
//! | Relora / Rust | SQLite storage | Column declaration to use |
//! |---|---|---|
//! | `bool` | `INTEGER` 0/1 | `INTEGER NOT NULL CHECK (col IN (0,1))` |
//! | `i16`/`i32`/`i64` | `INTEGER` | `INTEGER` |
//! | `f32`/`f64` | `REAL` | `REAL` |
//! | `String`, text enums | `TEXT` | `TEXT` |
//! | `Vec<u8>` | `BLOB` | `BLOB` |
//! | `Uuid` | `TEXT` (hyphenated lowercase; 16-byte `BLOB` also decodes) | `TEXT` |
//! | `jiff::Timestamp` | `TEXT`, fixed-width RFC 3339 UTC (`2026-12-21T01:02:03.000000000Z`) | `TEXT` |
//! | `jiff::civil::Date` | `TEXT` ISO (`2026-12-21`) | `TEXT` |
//! | `jiff::civil::Time` | `TEXT` fixed-width (`01:02:03.000000000`) | `TEXT` |
//! | `serde_json::Value` | `TEXT` JSON | `TEXT` |
//! | arrays (`Vec<T>`) | **unsupported** (encode/decode error) | — |
//!
//! Timestamps are text, not integer epoch: epoch integers are
//! ambiguous between seconds/milliseconds/microseconds, and
//! fixed-width RFC 3339 text sorts lexicographically in
//! chronological order, so `ORDER BY`, range filters, and cursor
//! pagination behave as on Postgres. Years outside `0000..=9999`
//! are encode errors (they would break that ordering). Schema
//! defaults should produce the same spelling, e.g.
//! `DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))` (millisecond
//! width also sorts correctly against nanosecond-width values
//! only within the same second prefix — prefer letting Relora
//! stamp managed columns, which it does client-side on SQLite,
//! and use the `strftime` default only as a backstop).
//! `CURRENT_TIMESTAMP` defaults (`YYYY-MM-DD HH:MM:SS`, UTC) also
//! decode, but do not sort correctly against RFC 3339 text, so
//! do not mix spellings in one column.
//!
//! JSON is stored as text and compared as text: equality is
//! spelling-sensitive (key order/whitespace), unlike Postgres
//! `JSONB`. Relora always binds its own canonical serialization,
//! so values written through Relora compare consistently.
//! Ordering is likewise text ordering of the stored spelling,
//! not JSON structural ordering: `{"a":10}` sorts before
//! `{"a":2}` as text, and numbers/strings/objects do not
//! order by type the way `JSONB` orders them. Do not rely on
//! `ORDER BY` over JSON columns matching Postgres; order by an
//! extracted scalar instead.
//!
//! UUIDs are bound as hyphenated lowercase text, and that is
//! the only spelling Relora writes. Decoding accepts any
//! spelling SQLite text can hold (upper-case, braced,
//! unhyphenated) plus 16-byte blobs, but *comparison* is text
//! comparison under the column's collation: a row stored
//! upper-case by another writer will not match a Relora-bound
//! lowercase parameter in `WHERE uuid = ?`, a unique index
//! treats the spellings as distinct values, and ordering is
//! spelling order. Keep one spelling per column (Relora's),
//! or normalize externally written rows. The same applies to
//! text generally: the default `BINARY` collation compares
//! bytes exactly (case-sensitive, trailing spaces significant,
//! unlike Postgres `BPCHAR`); declaring a column
//! `COLLATE NOCASE`/`COLLATE RTRIM` changes equality,
//! uniqueness, and ordering for that column and can make
//! relation loading report unmatched rows (see `relora-core`
//! key canonicalization) — do not use non-`BINARY` collations
//! on key or unique columns unless that is the intent.
//!
//! # Locking
//!
//! SQLite locks the whole database for writers; there is no row
//! locking. User-requested `for_update`/`for_share`/
//! `skip_locked`/`no_wait` therefore return
//! [`relora_core::Error::InvalidQuery`] instead of silently
//! doing nothing. For write exclusion, run the work in an
//! immediate transaction ([`TxMode::Immediate`], the SQLite
//! equivalent of taking the write lock up front). Contention
//! past `busy_timeout` surfaces as
//! [`relora_core::Error::LockTimeout`] (retryable). That
//! bound holds on shared-cache in-memory databases too
//! (audit11 M1): their table/schema locks return
//! `SQLITE_LOCKED` immediately, bypassing SQLite's busy
//! handler, so Relora itself retries statements,
//! transaction begins, stream first rows, and the pool
//! reset gate until the `busy_timeout` deadline before
//! surfacing `LockTimeout` — contention is waited out,
//! never an instant failure and never a hang. Only the
//! lock wait is bounded; a merely slow statement is
//! never interrupted.
//! `RETURNING` and `ON CONFLICT ... DO UPDATE` upserts are
//! supported natively (SQLite >= 3.35; the bundled SQLite is
//! far newer).
//!
//! Honest parity gap: there is no SQLite equivalent of
//! Postgres' per-row lock granularity, `SKIP LOCKED` queue
//! patterns, or lock-wait observability (`pg_locks`). An
//! immediate transaction excludes *all* other writers for its
//! whole duration, and a contended writer waits up to
//! `busy_timeout` then fails — it cannot skip locked rows or
//! proceed on disjoint rows. Workloads built on
//! `FOR UPDATE SKIP LOCKED` (job queues) need a different
//! shape on SQLite (single-writer claim updates with
//! `RETURNING`, short immediate transactions), not a
//! transliteration.
//!
//! # Connection defaults
//!
//! `foreign_keys = ON` and `case_sensitive_like = ON` (so `LIKE`
//! matches Postgres semantics; `ILIKE` renders as
//! `LOWER(col) LIKE LOWER(?)`, folding ASCII only) are always
//! set. WAL journal mode is on by default for file databases
//! (see [`DatabaseOptions::wal`]); `busy_timeout` defaults to
//! 5 seconds. In-memory databases (`sqlite::memory:`) use
//! shared cache and keep one connection pinned so the database
//! does not vanish between pool checkouts;
//! `cache=private` in-memory URLs are rejected, since pooled
//! connections would each see a different empty database.
//!
//! URL access parameters are honored, never overridden by
//! options: `?mode=ro` opens read-only (a missing file is an
//! error and is not created), `mode=rw` requires an existing
//! file, `mode=rwc` creates it; an option contradicting the
//! URL mode is [`relora_core::Error::InvalidConfig`], as is
//! a `?vfs=` parameter (a custom VFS such as `unix-none`
//! would disable file locking). For a
//! literal filesystem path (temp files, names containing
//! `?`) use [`Database::connect_path`], which does no URL
//! parsing at all (and rejects an empty path, `":memory:"`,
//! and non-UTF8 paths instead of guessing).
//!
//! Pooled connections are reset on return and before reuse:
//! a transaction raw SQL left open is rolled back, changed
//! pragmas (`foreign_keys`, `case_sensitive_like`,
//! `defer_foreign_keys`, `query_only`,
//! `ignore_check_constraints`, `writable_schema`,
//! `busy_timeout`, `synchronous`, journal mode) are restored,
//! attached databases are detached, and temp objects are
//! dropped; a connection that cannot be reset is discarded.
//! Two pragmas no reset can undo: `hard_heap_limit`
//! (process-global; the pragma can only lower it, never
//! raise or deactivate it) and `schema_version` (a
//! persistent header cookie) — raw SQL setting either is a
//! process/database-wide act, not session state.
//! Raw transaction control (`BEGIN`/`COMMIT`) through the
//! pool executor therefore does not carry across checkouts —
//! use [`Database::transaction`] / [`Transaction`] for
//! transactional work. [`Database::from_pool`] cannot install
//! these hooks on a foreign pool; see
//! [`Database::from_pool_verified`] for its honest limits.
//!
//! [`Database::close`] is idempotent and closes the shared
//! pool for every clone; for in-memory databases it discards
//! the database, with no file cleanup needed.
//!
//! Raw SQL is available through `raw_*` methods gated by
//! [`relora_core::AssertSqlSafe`]; parameters are always bound
//! with `?` placeholders.
//!
//! Committing consumes the transaction, so use-after-commit is a
//! compile error:
//!
//! ```compile_fail
//! async fn misuse(tx: relora_sqlite::Transaction) -> relora_core::Result<()> {
//!     tx.commit().await?;
//!     tx.rollback().await
//! }
//! ```
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

mod database;
mod error_map;
mod execute;
mod stream;
mod transaction;

pub use database::{Database, DatabaseOptions};
pub use transaction::{Transaction, TxMode, TxOptions};

/// Re-exported sqlx pool type for bring-your-own-pool interop.
pub use sqlx::sqlite::SqlitePool;

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

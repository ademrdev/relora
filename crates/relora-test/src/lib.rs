//! Test support: test-database setup with automatic migrations,
//! per-test rollback isolation, factories, and query-count assertions.
//!
//! Relora intentionally provides no mock database; tests run against a
//! real Postgres.
//!
//! # Status
//!
//! Early development (Phase 0 scaffold). The public API is not yet
//! implemented; this crate currently reserves the name and structure.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

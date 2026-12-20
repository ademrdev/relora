//! Postgres driver: connection pool, query execution, and row mapping,
//! built on sqlx.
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

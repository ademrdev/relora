//! Versioned SQL migration runner with checksum validation, advisory
//! locking, and transactional execution.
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

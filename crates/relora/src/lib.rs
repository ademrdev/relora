//! Relora: an async-first Rust ORM for Postgres.
//!
//! Relora is a thin, SQL-shaped, type-safe ORM: plain structs, a typed
//! query builder as the foundation, and Active Record convenience for
//! simple CRUD. Models are defined once with `#[derive(Model)]`.
//!
//! # Status
//!
//! Early development (Phase 0 scaffold). The public API described in the
//! project design is not yet implemented; this release reserves the crate
//! name and workspace structure. Do not use in production.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

/// Re-export of the `Model` derive macro (placeholder in Phase 0).
pub use relora_macros::Model;

/// Core types re-exported from `relora-core`.
pub mod core {
    pub use relora_core::*;
}

/// Postgres driver re-export (enabled by the default `postgres` feature).
#[cfg(feature = "postgres")]
pub mod postgres {
    pub use relora_postgres::*;
}

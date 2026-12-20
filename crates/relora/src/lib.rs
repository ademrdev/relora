//! Relora: an async-first Rust ORM for Postgres.
//!
//! Relora is a thin, SQL-shaped, type-safe ORM: plain structs, a typed
//! query builder as the foundation, and Active Record convenience for
//! simple CRUD. Models are defined once with `#[derive(Model)]`.
//!
//! # Status
//!
//! Early development. Migrations (`relora_migrate`) are implemented;
//! the ORM query/CRUD API arrives in Phase 2. Do not use in production.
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

/// Postgres driver re-export (enabled by the default `postgres` feature).
#[cfg(feature = "postgres")]
pub mod postgres {
    pub use relora_postgres::*;
}

//! Core types for Relora: model metadata, values, conditions, SQL
//! generation, the executor boundary, and the typed error.
//!
//! This crate is runtime-agnostic: it does not depend on Tokio or
//! sqlx. Backends (see `relora-postgres`) implement [`Executor`]
//! for their pool and transaction types.
//!
//! Most users should depend on the `relora` facade crate, which
//! re-exports this crate as `relora::core` and provides the
//! `#[derive(Model)]` macro. Generated code refers to
//! `<crate>::core::...`, so deriving against this crate directly
//! works with `#[relora(crate = "relora_core")]` thanks to the
//! self-re-export below.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

pub mod active;
pub mod bulk;
pub mod condition;
mod cursor;
pub mod error;
pub mod executor;
pub mod meta;
pub mod model;
pub mod pagination;
pub mod query;
pub mod sql;
mod statement;
pub mod value;

pub use active::ActiveRecord;
pub use bulk::Upsert;
pub use condition::{Condition, Direction, Op, Order};
pub use error::{ConstraintKind, ConstraintViolation, DatabaseError, Error, ErrorKind, Result};
pub use executor::{Executor, RawRow};
pub use meta::{ColumnFlags, ColumnMeta, ColumnType, TableMeta};
pub use model::{Column, Model, check_value_count, escape_like_pattern};
pub use pagination::{CursorPage, Page};
pub use query::Query;
pub use sql::{AssertSqlSafe, Sql, SqlProvenance};
pub use value::{
    ArrayElement, ArrayElementType, FromValue, IntoValue, TextEnum, Value, text_enum_from_value,
    text_enum_to_value,
};

/// Self re-export so generated code can use `<crate>::core::...`
/// uniformly whether the crate path is the `relora` facade or
/// `relora_core` itself.
pub mod core {
    pub use crate::*;
}

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

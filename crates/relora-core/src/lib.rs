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
pub mod aggregate;
pub mod bulk;
pub mod condition;
mod cursor;
pub mod dialect;
pub mod error;
pub mod executor;
pub mod include_set;
pub mod include_spec;
pub mod join;
mod key_map;
pub mod loaded;
pub mod meta;
pub mod model;
pub mod pagination;
pub mod query;
pub mod relation;
mod relation_load;
pub mod schema;
pub mod sql;
mod statement;
pub mod value;

pub use active::ActiveRecord;
pub use aggregate::{
    Aggregate, AggregateQuery, GroupKey, GroupedAggregateQuery, GroupedQuery, Having, MinMax,
    Numeric, count,
};
pub use bulk::Upsert;
pub use condition::{Condition, Direction, Op, Order};
pub use dialect::Dialect;
pub use error::{ConstraintKind, ConstraintViolation, DatabaseError, Error, ErrorKind, Result};
pub use executor::{Executor, ModelStream, RawRow, Stream, stream_error};
pub use include_set::{AppendInclude, IncludeSet, IncludeSucc, IncludeZero, Includes};
pub use include_spec::{IncludeArg, IncludeMarker, IncludeSpec};
pub use join::{InnerJoinQuery, JoinKind, JoinOn, LeftJoinQuery};
pub use loaded::{IncludeQuery, Loaded};
pub use meta::{ColumnFlags, ColumnMeta, ColumnType, TableMeta};
pub use model::{Column, Model, check_value_count, escape_like_pattern};
pub use pagination::{CursorPage, Page};
pub use query::Query;
pub use relation::{Relation, RelationKind, RelationMarker, RelationMeta, relation_column_exists};
pub use schema::{
    ActualColumn, ActualSchema, ActualTable, DriftFinding, DriftKind, DriftReport, DriftSeverity,
    MANIFEST_VERSION, MAX_MANIFEST_BYTES, ManifestColumn, ManifestTable, SchemaManifest,
    SchemaManifestBuilder, column_type_label, diff_schema, schema_manifest,
};
pub use sql::{AssertSqlSafe, OwnedSql, Sql, SqlProvenance};
pub use value::{
    ArrayElement, ArrayElementType, FromValue, IntoValue, TextEnum, Value, text_enum_from_value,
    text_enum_to_value,
};

/// Re-export of [jiff](https://docs.rs/jiff), whose
/// [`jiff::Timestamp`], [`jiff::civil::Date`], and
/// [`jiff::civil::Time`] are Relora's date/time field types, so
/// models can name them without a direct jiff dependency.
pub use jiff;

/// Self re-export so generated code can use `<crate>::core::...`
/// uniformly whether the crate path is the `relora` facade or
/// `relora_core` itself.
pub mod core {
    pub use crate::*;
}

/// Crate version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Lazy relation loading entry points for generated accessor
/// methods, plus the loader plumbing named in hidden
/// signatures. Not public API.
#[doc(hidden)]
pub use loaded::RelationSlot;
#[doc(hidden)]
pub use relation_load::{ErasedExecutor, RelationLoader, load_relation_many, load_relation_one};

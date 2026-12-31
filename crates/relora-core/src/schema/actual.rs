//! The actual (introspected) schema types and column-type labels.

use crate::meta::{ColumnFlags, ColumnType};
use crate::value::ArrayElementType;

/// The actual schema of one Postgres schema, as introspected
/// by a backend (`relora-postgres` fills this in).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActualSchema {
    /// Postgres schema name that was introspected.
    pub schema: String,
    /// Tables found, in name order.
    pub tables: Vec<ActualTable>,
}

/// One actual table found by introspection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActualTable {
    /// Table name.
    pub name: String,
    /// Columns in ordinal order.
    pub columns: Vec<ActualColumn>,
}

/// One actual column found by introspection.
///
/// Attributes reuse [`ColumnFlags`]: `NULLABLE` accepts NULL,
/// `PRIMARY_KEY` is part of the primary key, `UNIQUE` alone
/// has a unique constraint or a non-partial, non-expression
/// single-column unique index, `GENERATED` is an identity or
/// generated column, `HAS_DEFAULT` has a default expression
/// (identity/serial count).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActualColumn {
    /// Column name.
    pub name: String,
    /// Model type the Postgres type maps to;
    /// [`ColumnType::Unknown`] when it has no model equivalent.
    pub ty: ColumnType,
    /// Postgres type as rendered by the server (e.g.
    /// `character varying(10)`, `timestamp with time zone`),
    /// for report messages.
    pub pg_type: String,
    /// Column attributes.
    pub flags: ColumnFlags,
}

impl ActualColumn {
    /// Creates an actual column with no flags.
    #[must_use]
    pub fn new(name: impl Into<String>, ty: ColumnType, pg_type: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ty,
            pg_type: pg_type.into(),
            flags: ColumnFlags::NONE,
        }
    }

    /// Sets the column attributes.
    #[must_use]
    pub const fn with_flags(mut self, flags: ColumnFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Column accepts NULL.
    #[must_use]
    pub const fn nullable(&self) -> bool {
        self.flags.contains(ColumnFlags::NULLABLE)
    }

    /// Column is part of the primary key.
    #[must_use]
    pub const fn primary_key(&self) -> bool {
        self.flags.contains(ColumnFlags::PRIMARY_KEY)
    }

    /// Column alone is unique (see the type docs).
    #[must_use]
    pub const fn unique(&self) -> bool {
        self.flags.contains(ColumnFlags::UNIQUE)
    }

    /// Column is an identity or generated column.
    #[must_use]
    pub const fn generated(&self) -> bool {
        self.flags.contains(ColumnFlags::GENERATED)
    }

    /// Column has a default expression.
    #[must_use]
    pub const fn has_default(&self) -> bool {
        self.flags.contains(ColumnFlags::HAS_DEFAULT)
    }
}

/// Short label for a column type, as used in manifest JSON and
/// report messages (`i64`, `text`, `array<uuid>`, ...).
#[must_use]
pub fn column_type_label(ty: ColumnType) -> String {
    match ty {
        ColumnType::Unknown => "unknown".to_owned(),
        ColumnType::Bool => "bool".to_owned(),
        ColumnType::I16 => "i16".to_owned(),
        ColumnType::I32 => "i32".to_owned(),
        ColumnType::I64 => "i64".to_owned(),
        ColumnType::F32 => "f32".to_owned(),
        ColumnType::F64 => "f64".to_owned(),
        ColumnType::Text => "text".to_owned(),
        ColumnType::Bytes => "bytes".to_owned(),
        ColumnType::Uuid => "uuid".to_owned(),
        ColumnType::Timestamp => "timestamp".to_owned(),
        ColumnType::Date => "date".to_owned(),
        ColumnType::Time => "time".to_owned(),
        ColumnType::Json => "json".to_owned(),
        ColumnType::Array(element) => format!("array<{}>", element.label()),
    }
}

/// Parses a [`column_type_label`] back into a type.
pub(crate) fn parse_column_type(label: &str) -> Option<ColumnType> {
    if let Some(element) = label
        .strip_prefix("array<")
        .and_then(|rest| rest.strip_suffix('>'))
    {
        return parse_element_type(element).map(ColumnType::Array);
    }
    Some(match label {
        "unknown" => ColumnType::Unknown,
        "bool" => ColumnType::Bool,
        "i16" => ColumnType::I16,
        "i32" => ColumnType::I32,
        "i64" => ColumnType::I64,
        "f32" => ColumnType::F32,
        "f64" => ColumnType::F64,
        "text" => ColumnType::Text,
        "bytes" => ColumnType::Bytes,
        "uuid" => ColumnType::Uuid,
        "timestamp" => ColumnType::Timestamp,
        "date" => ColumnType::Date,
        "time" => ColumnType::Time,
        "json" => ColumnType::Json,
        _ => return None,
    })
}

fn parse_element_type(label: &str) -> Option<ArrayElementType> {
    Some(match label {
        "bool" => ArrayElementType::Bool,
        "i16" => ArrayElementType::I16,
        "i32" => ArrayElementType::I32,
        "i64" => ArrayElementType::I64,
        "f32" => ArrayElementType::F32,
        "f64" => ArrayElementType::F64,
        "text" => ArrayElementType::Text,
        "bytes" => ArrayElementType::Bytes,
        "uuid" => ArrayElementType::Uuid,
        "timestamp" => ArrayElementType::Timestamp,
        "date" => ArrayElementType::Date,
        "time" => ArrayElementType::Time,
        "json" => ArrayElementType::Json,
        _ => return None,
    })
}

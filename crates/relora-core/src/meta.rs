//! Static model metadata produced by `#[derive(Model)]`.
//!
//! Metadata is plain `const` data: no allocation, no registration,
//! no runtime reflection. The query builder and Active Record layers
//! read it to generate SQL and to know which columns are managed
//! (generated keys, timestamps, soft-delete, optimistic-lock
//! version).

use crate::value::{ArrayElementType, Value};

/// The value type of a column, as declared by the model field.
///
/// Recorded by the derive so runtime validation (for example
/// pagination-cursor keys) can check value shapes against the
/// model instead of trusting caller-supplied data. `Unknown` is
/// for hand-written metadata and custom field types; validation
/// that needs a type skips `Unknown` columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[non_exhaustive]
pub enum ColumnType {
    /// Type not recorded (hand-written metadata / custom type).
    #[default]
    Unknown,
    /// `BOOLEAN`.
    Bool,
    /// `SMALLINT`.
    I16,
    /// `INTEGER`.
    I32,
    /// `BIGINT`.
    I64,
    /// `REAL`.
    F32,
    /// `DOUBLE PRECISION`.
    F64,
    /// `TEXT` / `VARCHAR` / text enums.
    Text,
    /// `BYTEA`.
    Bytes,
    /// `UUID`.
    Uuid,
    /// `TIMESTAMPTZ`.
    Timestamp,
    /// `DATE`.
    Date,
    /// `TIME`.
    Time,
    /// `JSONB`.
    Json,
    /// A Postgres array with the given element type.
    Array(ArrayElementType),
}

impl ColumnType {
    /// `true` when `value` has this column's shape. `Unknown`
    /// accepts anything; NULL is accepted here (nullability is a
    /// separate flag, checked by callers that care).
    #[must_use]
    pub fn matches(self, value: &Value) -> bool {
        if value.is_null() {
            return true;
        }
        match (self, value) {
            (Self::Unknown, _)
            | (Self::Bool, Value::Bool(_))
            | (Self::I16, Value::I16(_))
            | (Self::I32, Value::I32(_))
            | (Self::I64, Value::I64(_))
            | (Self::F32, Value::F32(_))
            | (Self::F64, Value::F64(_))
            | (Self::Text, Value::Text(_))
            | (Self::Bytes, Value::Bytes(_))
            | (Self::Uuid, Value::Uuid(_))
            | (Self::Timestamp, Value::Timestamp(_))
            | (Self::Date, Value::Date(_))
            | (Self::Time, Value::Time(_))
            | (Self::Json, Value::Json(_)) => true,
            (
                Self::Array(element),
                Value::Array {
                    element: actual, ..
                },
            ) => element == *actual,
            _ => false,
        }
    }
}

/// Boolean column attributes as a flag set, so [`ColumnMeta`] stays
/// small `const` data.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ColumnFlags(u16);

impl ColumnFlags {
    /// No flags set.
    pub const NONE: Self = Self(0);
    /// Field is `Option<T>`.
    pub const NULLABLE: Self = Self(1 << 0);
    /// The single primary-key column.
    pub const PRIMARY_KEY: Self = Self(1 << 1);
    /// Database generates the value; excluded from inserts.
    pub const GENERATED: Self = Self(1 << 2);
    /// Unique constraint; generates a `find_by_<field>` method.
    pub const UNIQUE: Self = Self(1 << 3);
    /// Database default; optional on insert.
    pub const HAS_DEFAULT: Self = Self(1 << 4);
    /// `created_at` timestamp column.
    pub const CREATED_AT: Self = Self(1 << 5);
    /// `updated_at` timestamp column.
    pub const UPDATED_AT: Self = Self(1 << 6);
    /// Soft-delete timestamp column.
    pub const SOFT_DELETE: Self = Self(1 << 7);
    /// Optimistic-locking version column.
    pub const VERSION: Self = Self(1 << 8);
    /// Value must never appear in logs or `Debug` output.
    pub const SENSITIVE: Self = Self(1 << 9);

    /// Combines two flag sets.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns `true` when all flags in `other` are set.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Removes the flags in `other`.
    #[must_use]
    pub const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }
}

impl std::ops::BitOr for ColumnFlags {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self {
        self.union(rhs)
    }
}

/// Metadata for one model column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColumnMeta {
    /// Database column name.
    pub name: &'static str,
    /// Rust struct field name.
    pub field: &'static str,
    /// Column attributes.
    pub flags: ColumnFlags,
    /// Declared value type of the column.
    pub ty: ColumnType,
}

impl ColumnMeta {
    /// Creates metadata with no flags; generated code unions in the
    /// flags that apply. Const so it can live in `static` data.
    #[must_use]
    pub const fn new(name: &'static str, field: &'static str) -> Self {
        Self {
            name,
            field,
            flags: ColumnFlags::NONE,
            ty: ColumnType::Unknown,
        }
    }

    /// Creates metadata with the given flags.
    #[must_use]
    pub const fn with_flags(name: &'static str, field: &'static str, flags: ColumnFlags) -> Self {
        Self {
            name,
            field,
            flags,
            ty: ColumnType::Unknown,
        }
    }

    /// Creates metadata with flags and a declared value type.
    /// Generated code uses this so cursor validation can check
    /// key shapes against the model.
    #[must_use]
    pub const fn with_type(
        name: &'static str,
        field: &'static str,
        flags: ColumnFlags,
        ty: ColumnType,
    ) -> Self {
        Self {
            name,
            field,
            flags,
            ty,
        }
    }

    /// `true` when the field is `Option<T>`.
    #[must_use]
    pub const fn nullable(&self) -> bool {
        self.flags.contains(ColumnFlags::NULLABLE)
    }

    /// `true` for the primary-key column.
    #[must_use]
    pub const fn primary_key(&self) -> bool {
        self.flags.contains(ColumnFlags::PRIMARY_KEY)
    }

    /// `true` when the database generates the value.
    #[must_use]
    pub const fn generated(&self) -> bool {
        self.flags.contains(ColumnFlags::GENERATED)
    }

    /// `true` when the column has a unique constraint.
    #[must_use]
    pub const fn unique(&self) -> bool {
        self.flags.contains(ColumnFlags::UNIQUE)
    }

    /// `true` when the column has a database default.
    #[must_use]
    pub const fn has_default(&self) -> bool {
        self.flags.contains(ColumnFlags::HAS_DEFAULT)
    }

    /// `true` for the `created_at` column.
    #[must_use]
    pub const fn created_at(&self) -> bool {
        self.flags.contains(ColumnFlags::CREATED_AT)
    }

    /// `true` for the `updated_at` column.
    #[must_use]
    pub const fn updated_at(&self) -> bool {
        self.flags.contains(ColumnFlags::UPDATED_AT)
    }

    /// `true` for the soft-delete column.
    #[must_use]
    pub const fn soft_delete(&self) -> bool {
        self.flags.contains(ColumnFlags::SOFT_DELETE)
    }

    /// `true` for the optimistic-locking version column.
    #[must_use]
    pub const fn version(&self) -> bool {
        self.flags.contains(ColumnFlags::VERSION)
    }

    /// `true` when the value must never be logged.
    #[must_use]
    pub const fn sensitive(&self) -> bool {
        self.flags.contains(ColumnFlags::SENSITIVE)
    }

    /// `true` when Relora manages the value (generated, timestamps,
    /// soft-delete, version): excluded from `NewX` and `UpdateX`.
    #[must_use]
    pub const fn is_managed(&self) -> bool {
        self.generated()
            || self.created_at()
            || self.updated_at()
            || self.soft_delete()
            || self.version()
    }
}

/// Metadata for one model table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TableMeta {
    /// Database table name.
    pub name: &'static str,
    /// Columns in struct-field order (skipped fields excluded).
    pub columns: &'static [ColumnMeta],
}

impl TableMeta {
    /// The primary-key column, if the metadata declares one.
    /// Derived models always have exactly one. Const so generated
    /// relation metadata can resolve a default `local_key`
    /// against the target model at compile time.
    #[must_use]
    pub const fn primary_key(&self) -> Option<&'static ColumnMeta> {
        let mut index = 0;
        while index < self.columns.len() {
            if self.columns[index].primary_key() {
                return Some(&self.columns[index]);
            }
            index += 1;
        }
        None
    }

    /// Looks up a column by database name.
    #[must_use]
    pub fn column(&self, name: &str) -> Option<&'static ColumnMeta> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// The `created_at` column, if declared.
    #[must_use]
    pub fn created_at_column(&self) -> Option<&'static ColumnMeta> {
        self.columns.iter().find(|c| c.created_at())
    }

    /// The `updated_at` column, if declared.
    #[must_use]
    pub fn updated_at_column(&self) -> Option<&'static ColumnMeta> {
        self.columns.iter().find(|c| c.updated_at())
    }

    /// The soft-delete column, if declared.
    #[must_use]
    pub fn soft_delete_column(&self) -> Option<&'static ColumnMeta> {
        self.columns.iter().find(|c| c.soft_delete())
    }

    /// The optimistic-locking version column, if declared.
    #[must_use]
    pub fn version_column(&self) -> Option<&'static ColumnMeta> {
        self.columns.iter().find(|c| c.version())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COLUMNS: &[ColumnMeta] = &[
        ColumnMeta::with_flags(
            "id",
            "id",
            ColumnFlags::PRIMARY_KEY.union(ColumnFlags::GENERATED),
        ),
        ColumnMeta::with_flags("email_address", "email", ColumnFlags::UNIQUE),
        ColumnMeta::with_flags(
            "deleted_at",
            "deleted_at",
            ColumnFlags::NULLABLE.union(ColumnFlags::SOFT_DELETE),
        ),
    ];

    #[test]
    fn lookups() {
        let table = TableMeta {
            name: "users",
            columns: COLUMNS,
        };
        assert_eq!(table.primary_key().map(|c| c.name), Some("id"));
        assert_eq!(
            table.column("email_address").map(|c| c.field),
            Some("email")
        );
        assert_eq!(table.column("nope"), None);
        assert_eq!(
            table.soft_delete_column().map(|c| c.name),
            Some("deleted_at")
        );
        assert_eq!(table.version_column(), None);
        assert!(COLUMNS[0].is_managed());
        assert!(!COLUMNS[1].is_managed());
        assert!(COLUMNS[2].is_managed());
        assert!(COLUMNS[2].nullable());
        assert!(!COLUMNS[1].nullable());
    }

    #[test]
    fn column_type_matches_values() {
        assert!(ColumnType::I64.matches(&Value::I64(1)));
        assert!(!ColumnType::I64.matches(&Value::Text("x".to_owned())));
        assert!(ColumnType::I64.matches(&Value::Null));
        assert!(ColumnType::Unknown.matches(&Value::Text("x".to_owned())));
        let tags = Value::array(ArrayElementType::Text, vec![]).unwrap();
        assert!(ColumnType::Array(ArrayElementType::Text).matches(&tags));
        assert!(!ColumnType::Array(ArrayElementType::I64).matches(&tags));
        assert!(!ColumnType::Text.matches(&tags));
    }
}

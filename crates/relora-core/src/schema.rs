//! Schema-drift checking: manifest types and the diff engine.
//!
//! Rust types are checked against model structs at compile time,
//! but nothing checks the structs against the live database: a
//! migration can rename a column, widen a type, or drop a unique
//! index and the first symptom is a runtime decode/constraint
//! error. `relora check` closes that gap.
//!
//! The CLI binary cannot know a user's Rust models, so the
//! expected schema travels as data: build a [`SchemaManifest`]
//! from model metadata in the application (or a small bin/test),
//! write it as JSON, and check a database against that file:
//!
//! ```ignore
//! let manifest = relora::SchemaManifest::builder()
//!     .model::<User>()
//!     .model::<Post>()
//!     .build()?;
//! std::fs::write("schema-manifest.json", manifest.to_json())?;
//! ```
//!
//! ```text
//! relora check --manifest schema-manifest.json --database-url "$DATABASE_URL"
//! ```
//!
//! Exit codes: `0` no error-severity drift, `1` drift found,
//! `2` the check itself failed (bad manifest, no connection,
//! unknown schema). Warning/info findings are reported but do
//! not change the exit code.
//!
//! # Type mapping (approximate, by design)
//!
//! Model types map to Postgres types as follows; anything else
//! is a type-mismatch finding. Lengths/precisions are not
//! checked (`VARCHAR(10)` satisfies a `String` field exactly
//! like `TEXT`), and neither are default expressions, check
//! constraints, foreign keys, or non-unique indexes.
//!
//! | Model type | Accepted Postgres type |
//! |---|---|
//! | `bool` | `boolean` |
//! | `i16` / `i32` / `i64` | `smallint` / `integer` / `bigint` (incl. `serial` family) |
//! | `f32` / `f64` | `real` / `double precision` |
//! | `String`, text enums | `text`, `varchar`, `char`/`bpchar` |
//! | `Vec<u8>` | `bytea` |
//! | `Uuid` | `uuid` |
//! | `jiff::Timestamp` | `timestamptz` only (naive `timestamp` mismatches, as on decode) |
//! | `jiff::civil::Date` / `Time` | `date` / `time` (not `timetz`) |
//! | `serde_json::Value` | `jsonb` only (plain `json` mismatches, as on decode) |
//! | `Vec<T>` | one-dimensional array of the element mapping above |
//!
//! Columns whose model type is unknown (custom field types)
//! are skipped by the type check; their name, nullability,
//! key, and uniqueness are still checked. Postgres types with
//! no model equivalent (`numeric`, `inet`, real enum types,
//! multi-dimensional arrays, ...) never match a known model
//! type and are reported with their Postgres type name.

mod actual;
mod diff;
mod json;

#[cfg(test)]
mod tests;

pub(crate) use actual::parse_column_type;
pub use actual::{ActualColumn, ActualSchema, ActualTable, column_type_label};
pub use diff::{DriftFinding, DriftKind, DriftReport, DriftSeverity, diff_schema};

use crate::error::{Error, Result};
use crate::meta::{ColumnFlags, ColumnMeta, ColumnType, TableMeta};
use crate::model::Model;

/// Current manifest format version.
pub const MANIFEST_VERSION: u32 = 1;

/// Maximum accepted manifest JSON size, in bytes (16 MiB —
/// tens of thousands of columns). [`SchemaManifest::from_json`]
/// rejects larger input before parsing, and `relora check`
/// refuses to read a larger file, so a stray huge file cannot
/// exhaust memory in a CI check.
pub const MAX_MANIFEST_BYTES: usize = 16 * 1024 * 1024;

/// The expected schema: every model table to check.
///
/// Build one with [`SchemaManifest::builder`] (collecting
/// models), [`schema_manifest`] (a single model), or
/// [`SchemaManifest::from_json`] (the file `relora check`
/// reads). [`validate`](SchemaManifest::validate) rejects empty
/// manifests, duplicate tables/columns, names containing
/// control characters (including newlines), and composite
/// primary keys (unsupported in v1, as in the derive).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchemaManifest {
    /// Format version; always [`MANIFEST_VERSION`] when built
    /// or parsed by this crate.
    pub version: u32,
    /// Expected tables, in declaration order.
    pub tables: Vec<ManifestTable>,
}

impl SchemaManifest {
    /// Starts a builder collecting models/tables.
    #[must_use]
    pub fn builder() -> SchemaManifestBuilder {
        SchemaManifestBuilder { tables: Vec::new() }
    }

    /// Checks structural validity (see the type docs).
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] describing the first
    /// problem found. Messages name tables/columns only.
    pub fn validate(&self) -> Result<()> {
        if self.version != MANIFEST_VERSION {
            return Err(Error::invalid_config(format!(
                "unsupported schema manifest version {} (expected {MANIFEST_VERSION})",
                self.version
            )));
        }
        if self.tables.is_empty() {
            return Err(Error::invalid_config(
                "schema manifest has no tables; an empty manifest would always pass",
            ));
        }
        // Hash set, not a prefix scan: validation stays
        // linear in manifest size (audit LOW).
        let mut seen_tables = std::collections::HashSet::with_capacity(self.tables.len());
        for table in &self.tables {
            if table.name.is_empty() {
                return Err(Error::invalid_config(
                    "schema manifest table with empty name",
                ));
            }
            validate_manifest_name(&table.name, "table")?;
            if !seen_tables.insert(table.name.as_str()) {
                return Err(Error::invalid_config(format!(
                    "schema manifest lists table {} twice",
                    table.name
                )));
            }
            table.validate()?;
        }
        Ok(())
    }
}

/// Rejects a manifest table/column name containing control
/// characters (including newline/carriage return/tab and
/// NUL; audit LOW). Names flow into drift reports, CLI
/// output, and logs one finding per line, so a crafted
/// manifest name must not inject extra lines. The error
/// deliberately does not echo the offending name.
pub(crate) fn validate_manifest_name(name: &str, what: &str) -> Result<()> {
    if name.chars().any(char::is_control) {
        return Err(Error::invalid_config(format!(
            "schema manifest {what} name contains control characters"
        )));
    }
    Ok(())
}

/// Collects models into a [`SchemaManifest`].
#[derive(Debug, Default)]
pub struct SchemaManifestBuilder {
    tables: Vec<ManifestTable>,
}

impl SchemaManifestBuilder {
    /// Adds model `M`'s table.
    #[must_use]
    pub fn model<M: Model>(mut self) -> Self {
        self.tables.push(ManifestTable::from_meta(M::TABLE));
        self
    }

    /// Adds a table from static metadata (hand-written models).
    #[must_use]
    pub fn table(mut self, meta: TableMeta) -> Self {
        self.tables.push(ManifestTable::from_meta(meta));
        self
    }

    /// Finishes and validates the manifest.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when the collected
    /// tables are structurally invalid (see
    /// [`SchemaManifest::validate`]).
    pub fn build(self) -> Result<SchemaManifest> {
        let manifest = SchemaManifest {
            version: MANIFEST_VERSION,
            tables: self.tables,
        };
        manifest.validate()?;
        Ok(manifest)
    }
}

/// Builds a one-table manifest from model `M`, validated
/// exactly like [`SchemaManifestBuilder::build`] (audit
/// MEDIUM: no construction path may yield an unvalidated
/// manifest that then passes a check by checking nothing).
///
/// For several models use [`SchemaManifest::builder`].
///
/// # Errors
///
/// Returns [`Error::InvalidConfig`] when the model's metadata
/// is structurally invalid (no columns, duplicate columns,
/// composite primary key).
pub fn schema_manifest<M: Model>() -> Result<SchemaManifest> {
    SchemaManifest::builder().model::<M>().build()
}

/// One expected table in a [`SchemaManifest`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestTable {
    /// Database table name.
    pub name: String,
    /// Expected columns, in model-field order.
    pub columns: Vec<ManifestColumn>,
}

impl ManifestTable {
    /// Builds the expected table from model metadata.
    #[must_use]
    pub fn from_meta(meta: TableMeta) -> Self {
        Self {
            name: meta.name.to_owned(),
            columns: meta.columns.iter().map(ManifestColumn::from_meta).collect(),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.columns.is_empty() {
            return Err(Error::invalid_config(format!(
                "schema manifest table {} has no columns",
                self.name
            )));
        }
        let mut primary_keys = 0_usize;
        let mut seen_columns = std::collections::HashSet::with_capacity(self.columns.len());
        for column in &self.columns {
            if column.name.is_empty() {
                return Err(Error::invalid_config(format!(
                    "schema manifest table {} has a column with empty name",
                    self.name
                )));
            }
            validate_manifest_name(&column.name, "column")?;
            if !seen_columns.insert(column.name.as_str()) {
                return Err(Error::invalid_config(format!(
                    "schema manifest lists column {}.{} twice",
                    self.name, column.name
                )));
            }
            primary_keys += usize::from(column.primary_key());
        }
        if primary_keys > 1 {
            return Err(Error::invalid_config(format!(
                "schema manifest table {} declares {primary_keys} primary-key \
                 columns; composite keys are not supported",
                self.name
            )));
        }
        Ok(())
    }
}

/// One expected column in a [`ManifestTable`].
///
/// Attributes reuse [`ColumnFlags`] (`NULLABLE`,
/// `PRIMARY_KEY`, `UNIQUE`, `GENERATED`, `HAS_DEFAULT` are the
/// flags the diff reads), with accessor methods mirroring
/// [`ColumnMeta`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestColumn {
    /// Database column name.
    pub name: String,
    /// Declared model type; [`ColumnType::Unknown`] skips the
    /// type check.
    pub ty: ColumnType,
    /// Column attributes.
    pub flags: ColumnFlags,
}

impl ManifestColumn {
    /// Creates an expected column with no flags.
    #[must_use]
    pub fn new(name: impl Into<String>, ty: ColumnType) -> Self {
        Self {
            name: name.into(),
            ty,
            flags: ColumnFlags::NONE,
        }
    }

    /// Sets the column attributes.
    #[must_use]
    pub const fn with_flags(mut self, flags: ColumnFlags) -> Self {
        self.flags = flags;
        self
    }

    /// Builds the expected column from model metadata.
    /// Managed/sensitive flags are dropped: only the five
    /// attributes the diff reads (and JSON round-trips) are
    /// kept, so a built manifest equals its parsed form.
    #[must_use]
    pub fn from_meta(meta: &ColumnMeta) -> Self {
        let mut flags = ColumnFlags::NONE;
        for flag in [
            ColumnFlags::NULLABLE,
            ColumnFlags::PRIMARY_KEY,
            ColumnFlags::UNIQUE,
            ColumnFlags::GENERATED,
            ColumnFlags::HAS_DEFAULT,
        ] {
            if meta.flags.contains(flag) {
                flags = flags.union(flag);
            }
        }
        Self {
            name: meta.name.to_owned(),
            ty: meta.ty,
            flags,
        }
    }

    /// Field is `Option<T>`.
    #[must_use]
    pub const fn nullable(&self) -> bool {
        self.flags.contains(ColumnFlags::NULLABLE)
    }

    /// The primary-key column.
    #[must_use]
    pub const fn primary_key(&self) -> bool {
        self.flags.contains(ColumnFlags::PRIMARY_KEY)
    }

    /// Declared `#[relora(unique)]`.
    #[must_use]
    pub const fn unique(&self) -> bool {
        self.flags.contains(ColumnFlags::UNIQUE)
    }

    /// Database generates the value (`#[relora(generated)]`).
    #[must_use]
    pub const fn generated(&self) -> bool {
        self.flags.contains(ColumnFlags::GENERATED)
    }

    /// Column has a database default (`#[relora(default)]`).
    #[must_use]
    pub const fn has_default(&self) -> bool {
        self.flags.contains(ColumnFlags::HAS_DEFAULT)
    }
}

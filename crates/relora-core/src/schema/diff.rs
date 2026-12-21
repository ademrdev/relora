//! The diff engine: expected manifest vs actual schema.

use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use serde_json::{Value as Json, json};

use super::{
    ActualColumn, ActualSchema, ActualTable, ManifestColumn, ManifestTable, SchemaManifest,
    column_type_label,
};
use crate::error::Result;
use crate::meta::ColumnType;

/// How serious a drift finding is.
///
/// Only [`Error`](DriftSeverity::Error) findings make
/// `relora check` exit `1`; warnings and info are reported
/// with exit `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DriftSeverity {
    /// The model and database disagree in a way that breaks
    /// queries, decoding, or writes.
    Error,
    /// Drift worth fixing that does not break the model
    /// (extra columns, missing defaults).
    Warning,
    /// Not drift the model cares about (tables the manifest
    /// does not mention, e.g. `_relora_migrations`).
    Info,
}

impl DriftSeverity {
    /// Short label: `error`, `warning`, or `info`.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

/// What kind of drift a finding reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DriftKind {
    /// A manifest table does not exist.
    MissingTable,
    /// A table exists that the manifest does not mention
    /// (info only).
    ExtraTable,
    /// A manifest column does not exist.
    MissingColumn,
    /// A column exists that the model does not declare.
    /// Warning, unless it is `NOT NULL` with no default and
    /// not generated — then every model insert (which omits
    /// it) fails, so it is an error.
    ExtraColumn,
    /// Column type does not match the model type.
    TypeMismatch,
    /// Nullability disagrees with `Option<T>` in either
    /// direction.
    NullabilityMismatch,
    /// The primary key is a different column (or set), or
    /// missing.
    PrimaryKeyMismatch,
    /// A `#[relora(unique)]` column has no single-column
    /// unique constraint/index (a partial or expression index
    /// does not count).
    UniqueMissing,
    /// A `#[relora(default)]` column has no database default
    /// (default expressions are not compared). Warning,
    /// unless the column is `NOT NULL` — inserts that omit
    /// it to take the default then fail, so it is an error.
    DefaultMissing,
    /// A `#[relora(generated)]` column is neither identity/
    /// generated nor defaulted. Warning, unless the column
    /// is `NOT NULL` — inserts omit generated columns, so
    /// they fail, making it an error.
    GeneratedMissing,
}

impl DriftKind {
    /// Short snake-case label, as used in JSON reports.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::MissingTable => "missing_table",
            Self::ExtraTable => "extra_table",
            Self::MissingColumn => "missing_column",
            Self::ExtraColumn => "extra_column",
            Self::TypeMismatch => "type_mismatch",
            Self::NullabilityMismatch => "nullability_mismatch",
            Self::PrimaryKeyMismatch => "primary_key_mismatch",
            Self::UniqueMissing => "unique_missing",
            Self::DefaultMissing => "default_missing",
            Self::GeneratedMissing => "generated_missing",
        }
    }

    /// The severity this kind carries by default.
    /// [`ExtraColumn`](DriftKind::ExtraColumn),
    /// [`DefaultMissing`](DriftKind::DefaultMissing), and
    /// [`GeneratedMissing`](DriftKind::GeneratedMissing)
    /// escalate to [`DriftSeverity::Error`] when the actual
    /// column is `NOT NULL` with no default/generated value,
    /// because model inserts then fail (see the variant
    /// docs); a finding's own `severity` field is
    /// authoritative.
    #[must_use]
    pub const fn severity(self) -> DriftSeverity {
        match self {
            Self::ExtraTable => DriftSeverity::Info,
            Self::ExtraColumn | Self::DefaultMissing | Self::GeneratedMissing => {
                DriftSeverity::Warning
            }
            Self::MissingTable
            | Self::MissingColumn
            | Self::TypeMismatch
            | Self::NullabilityMismatch
            | Self::PrimaryKeyMismatch
            | Self::UniqueMissing => DriftSeverity::Error,
        }
    }
}

/// One drift finding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftFinding {
    /// Severity (derived from `kind`).
    pub severity: DriftSeverity,
    /// What kind of drift this is.
    pub kind: DriftKind,
    /// Table the finding is about.
    pub table: String,
    /// Column the finding is about, when column-scoped.
    pub column: Option<String>,
    /// Human-readable explanation (names and types only).
    pub message: String,
}

impl DriftFinding {
    fn new(kind: DriftKind, table: &str, column: Option<&str>, message: String) -> Self {
        Self::with_severity(kind, kind.severity(), table, column, message)
    }

    fn with_severity(
        kind: DriftKind,
        severity: DriftSeverity,
        table: &str,
        column: Option<&str>,
        message: String,
    ) -> Self {
        Self {
            severity,
            kind,
            table: table.to_owned(),
            column: column.map(str::to_owned),
            message,
        }
    }
}

/// Escapes control characters (`\n`, `\r`, `\t`, other
/// C0/C1 controls as `\u{...}`) for one-line text output.
fn escape_control(text: &str) -> String {
    if !text.chars().any(char::is_control) {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(out, "\\u{{{:x}}}", ch as u32);
            }
            ch => out.push(ch),
        }
    }
    out
}

/// Severity for drift where the model insert omits the
/// column (extra, defaulted, or generated columns): an
/// error when the actual column is `NOT NULL` with neither
/// a default nor a generated/identity value, because the
/// insert then violates `NOT NULL`; otherwise a warning
/// (the insert succeeds, storing NULL or the default).
fn omitted_column_severity(actual: &ActualColumn) -> DriftSeverity {
    if !actual.nullable() && !actual.has_default() && !actual.generated() {
        DriftSeverity::Error
    } else {
        DriftSeverity::Warning
    }
}

/// The result of checking a manifest against an actual schema.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftReport {
    /// Postgres schema that was checked.
    pub schema: String,
    /// Manifest tables checked.
    pub tables_checked: usize,
    /// Findings in manifest order, extra tables last.
    pub findings: Vec<DriftFinding>,
}

impl DriftReport {
    /// `true` when any finding is error-severity.
    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.severity == DriftSeverity::Error)
    }

    /// Process exit code for `relora check`: `1` on
    /// error-severity drift, else `0`. (`2` is reserved for
    /// the check itself failing.)
    #[must_use]
    pub fn exit_code(&self) -> i32 {
        i32::from(self.has_errors())
    }

    /// Renders the report as human-readable text, one finding
    /// per line plus a summary line.
    #[must_use]
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        for finding in &self.findings {
            // One finding per line: escape control
            // characters so a database object name
            // containing a newline (legal in quoted
            // Postgres identifiers) cannot inject extra
            // report lines. Manifest names are rejected
            // with control characters at validation; actual
            // names come from the database and cannot be.
            let _ = writeln!(
                out,
                "{}: {}",
                finding.severity.label(),
                escape_control(&finding.message)
            );
        }
        let errors = self.count(DriftSeverity::Error);
        let warnings = self.count(DriftSeverity::Warning);
        let infos = self.count(DriftSeverity::Info);
        if errors == 0 {
            let _ = writeln!(
                out,
                "ok: {} table(s) checked in schema {} \
                 ({warnings} warning(s), {infos} info)",
                self.tables_checked,
                escape_control(&self.schema)
            );
        } else {
            let _ = writeln!(
                out,
                "drift: {errors} error(s), {warnings} warning(s), {infos} info \
                 across {} table(s) checked in schema {}",
                self.tables_checked,
                escape_control(&self.schema)
            );
        }
        out
    }

    /// Renders the report as pretty JSON:
    /// `{schema, ok, tables_checked, findings: [{severity,
    /// kind, table, column, message}]}`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let findings: Vec<Json> = self
            .findings
            .iter()
            .map(|finding| {
                json!({
                    "severity": finding.severity.label(),
                    "kind": finding.kind.label(),
                    "table": finding.table,
                    "column": finding.column,
                    "message": finding.message,
                })
            })
            .collect();
        let report = json!({
            "schema": self.schema,
            "ok": !self.has_errors(),
            "tables_checked": self.tables_checked,
            "findings": findings,
        });
        // Serializing plain strings/numbers/bools cannot fail;
        // fall back to a minimal object rather than panicking.
        serde_json::to_string_pretty(&report)
            .unwrap_or_else(|_| "{\"ok\":false,\"findings\":[]}".to_owned())
    }

    fn count(&self, severity: DriftSeverity) -> usize {
        self.findings
            .iter()
            .filter(|finding| finding.severity == severity)
            .count()
    }
}

/// Diffs an expected manifest against an actual schema.
///
/// Pure and deterministic: findings follow manifest table/
/// column order, then extra tables in name order.
///
/// The manifest is validated first (audit MEDIUM): an empty
/// or otherwise structurally invalid manifest is an error,
/// never a clean report — a hand-built
/// `SchemaManifest { tables: vec![], .. }` must not pass a
/// schema check by checking nothing.
///
/// # Errors
///
/// Returns [`Error::InvalidConfig`](crate::Error::InvalidConfig)
/// when the manifest fails [`SchemaManifest::validate`].
pub fn diff_schema(expected: &SchemaManifest, actual: &ActualSchema) -> Result<DriftReport> {
    expected.validate()?;
    // Hash indexes, not nested scans: diffing stays linear
    // in schema size (audit LOW). First occurrence wins,
    // matching the previous `find` semantics for a
    // hand-built actual schema with duplicate names.
    let mut actual_by_name: HashMap<&str, &ActualTable> =
        HashMap::with_capacity(actual.tables.len());
    for table in &actual.tables {
        actual_by_name.entry(table.name.as_str()).or_insert(table);
    }
    let expected_names: HashSet<&str> = expected.tables.iter().map(|t| t.name.as_str()).collect();
    let mut findings = Vec::new();
    for table in &expected.tables {
        match actual_by_name.get(table.name.as_str()).copied() {
            None => findings.push(DriftFinding::new(
                DriftKind::MissingTable,
                &table.name,
                None,
                format!("table {} is missing", table.name),
            )),
            Some(actual_table) => diff_table(table, actual_table, &mut findings),
        }
    }
    let mut extra: Vec<&ActualTable> = actual
        .tables
        .iter()
        .filter(|t| !expected_names.contains(t.name.as_str()))
        .collect();
    extra.sort_by(|a, b| a.name.cmp(&b.name));
    for table in extra {
        findings.push(DriftFinding::new(
            DriftKind::ExtraTable,
            &table.name,
            None,
            format!("table {} exists but is not in the manifest", table.name),
        ));
    }
    Ok(DriftReport {
        schema: actual.schema.clone(),
        tables_checked: expected.tables.len(),
        findings,
    })
}

fn diff_table(expected: &ManifestTable, actual: &ActualTable, findings: &mut Vec<DriftFinding>) {
    let mut actual_by_name: HashMap<&str, &ActualColumn> =
        HashMap::with_capacity(actual.columns.len());
    for column in &actual.columns {
        actual_by_name.entry(column.name.as_str()).or_insert(column);
    }
    let expected_names: HashSet<&str> = expected.columns.iter().map(|c| c.name.as_str()).collect();
    for column in &expected.columns {
        match actual_by_name.get(column.name.as_str()).copied() {
            None => findings.push(DriftFinding::new(
                DriftKind::MissingColumn,
                &expected.name,
                Some(&column.name),
                format!("column {}.{} is missing", expected.name, column.name),
            )),
            Some(actual_column) => {
                diff_column(expected, column, actual_column, findings);
            }
        }
    }
    for column in &actual.columns {
        if !expected_names.contains(column.name.as_str()) {
            let severity = omitted_column_severity(column);
            let suffix = if severity == DriftSeverity::Error {
                "; it is NOT NULL with no default, so model inserts \
                 (which omit it) will fail"
            } else {
                ""
            };
            findings.push(DriftFinding::with_severity(
                DriftKind::ExtraColumn,
                severity,
                &expected.name,
                Some(&column.name),
                format!(
                    "column {}.{} ({}) exists but is not in the model{suffix}",
                    expected.name, column.name, column.pg_type
                ),
            ));
        }
    }
    diff_primary_key(expected, actual, findings);
}

fn diff_column(
    table: &ManifestTable,
    expected: &ManifestColumn,
    actual: &ActualColumn,
    findings: &mut Vec<DriftFinding>,
) {
    let qualified = format!("{}.{}", table.name, expected.name);
    if expected.ty != ColumnType::Unknown && expected.ty != actual.ty {
        findings.push(DriftFinding::new(
            DriftKind::TypeMismatch,
            &table.name,
            Some(&expected.name),
            format!(
                "column {qualified} has type {} but the model expects {}",
                actual.pg_type,
                column_type_label(expected.ty)
            ),
        ));
    }
    if expected.nullable() != actual.nullable() {
        let (model, database) = if expected.nullable() {
            ("nullable (Option<T>)", "NOT NULL")
        } else {
            ("NOT NULL", "nullable")
        };
        findings.push(DriftFinding::new(
            DriftKind::NullabilityMismatch,
            &table.name,
            Some(&expected.name),
            format!("column {qualified} is {database} but the model expects {model}"),
        ));
    }
    if expected.unique() && !actual.unique() && !actual.primary_key() {
        findings.push(DriftFinding::new(
            DriftKind::UniqueMissing,
            &table.name,
            Some(&expected.name),
            format!(
                "column {qualified} is declared unique but has no \
                 single-column unique constraint or index"
            ),
        ));
    }
    if expected.generated() && !actual.generated() && !actual.has_default() {
        let severity = omitted_column_severity(actual);
        let suffix = if severity == DriftSeverity::Error {
            "; it is NOT NULL, so inserts (which omit generated \
             columns) will fail"
        } else {
            ""
        };
        findings.push(DriftFinding::with_severity(
            DriftKind::GeneratedMissing,
            severity,
            &table.name,
            Some(&expected.name),
            format!(
                "column {qualified} is declared generated but is neither \
                 identity/generated nor defaulted{suffix}"
            ),
        ));
    } else if expected.has_default() && !actual.has_default() && !actual.generated() {
        let severity = omitted_column_severity(actual);
        let suffix = if severity == DriftSeverity::Error {
            "; it is NOT NULL, so inserts that omit it to take \
             the default will fail"
        } else {
            ""
        };
        findings.push(DriftFinding::with_severity(
            DriftKind::DefaultMissing,
            severity,
            &table.name,
            Some(&expected.name),
            format!("column {qualified} is declared with a default but has none{suffix}"),
        ));
    }
}

fn diff_primary_key(
    expected: &ManifestTable,
    actual: &ActualTable,
    findings: &mut Vec<DriftFinding>,
) {
    let expected_pk: Vec<&str> = expected
        .columns
        .iter()
        .filter(|c| c.primary_key())
        .map(|c| c.name.as_str())
        .collect();
    let actual_pk: Vec<&str> = actual
        .columns
        .iter()
        .filter(|c| c.primary_key())
        .map(|c| c.name.as_str())
        .collect();
    if expected_pk != actual_pk {
        findings.push(DriftFinding::new(
            DriftKind::PrimaryKeyMismatch,
            &expected.name,
            expected_pk.first().copied(),
            format!(
                "table {} primary key is ({}) but the model expects ({})",
                expected.name,
                actual_pk.join(", "),
                expected_pk.join(", ")
            ),
        ));
    }
}

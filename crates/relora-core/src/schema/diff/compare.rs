//! The comparison itself: manifest vs actual schema, table by
//! table and column by column.

use std::collections::{HashMap, HashSet};

use super::super::{
    ActualColumn, ActualSchema, ActualTable, ManifestColumn, ManifestTable, SchemaManifest,
    column_type_label,
};
use super::{DriftFinding, DriftKind, DriftReport, DriftSeverity, omitted_column_severity};
use crate::error::Result;
use crate::meta::ColumnType;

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

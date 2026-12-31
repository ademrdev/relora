//! Property-based tests for the schema diff (spec 0001 PR 7).
//!
//! Invariants: diffing a manifest against an actual schema that
//! matches it exactly is empty (convergence/idempotence);
//! diffing is deterministic — same inputs, same report, same
//! rendered text and JSON; extra actual tables add only
//! info-severity findings and never change the exit code; a
//! manifest survives its JSON round-trip; arbitrary manifest
//! text never panics the parser.

use proptest::prelude::*;

use super::super::{
    ActualColumn, ActualSchema, ActualTable, DriftKind, DriftSeverity, MANIFEST_VERSION,
    ManifestColumn, ManifestTable, SchemaManifest, column_type_label, diff_schema,
};
use crate::error::Error;
use crate::meta::{ColumnFlags, ColumnType};
use crate::value::ArrayElementType;

/// One generated column: type plus the five flags the diff reads
/// (nullable, primary key, unique, generated, has default).
type ColumnSpec = (ColumnType, [bool; 5]);

fn column_type() -> impl Strategy<Value = ColumnType> {
    proptest::sample::select(vec![
        ColumnType::Unknown,
        ColumnType::Bool,
        ColumnType::I16,
        ColumnType::I32,
        ColumnType::I64,
        ColumnType::F32,
        ColumnType::F64,
        ColumnType::Text,
        ColumnType::Bytes,
        ColumnType::Uuid,
        ColumnType::Timestamp,
        ColumnType::Date,
        ColumnType::Time,
        ColumnType::Json,
        ColumnType::Array(ArrayElementType::I64),
        ColumnType::Array(ArrayElementType::Text),
        ColumnType::Array(ArrayElementType::Uuid),
    ])
}

fn column_spec() -> impl Strategy<Value = ColumnSpec> {
    (
        column_type(),
        (
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
            any::<bool>(),
        ),
    )
        .prop_map(|(ty, (a, b, c, d, e))| (ty, [a, b, c, d, e]))
}

fn flags(spec: ColumnSpec, allow_primary_key: bool) -> ColumnFlags {
    let mut flags = ColumnFlags::NONE;
    for (set, flag) in spec.1.into_iter().zip([
        ColumnFlags::NULLABLE,
        ColumnFlags::PRIMARY_KEY,
        ColumnFlags::UNIQUE,
        ColumnFlags::GENERATED,
        ColumnFlags::HAS_DEFAULT,
    ]) {
        if set && (allow_primary_key || flag != ColumnFlags::PRIMARY_KEY) {
            flags = flags.union(flag);
        }
    }
    flags
}

/// Table/column counts and shapes vary; names are positional
/// (`t0`, `c1`, ...) so uniqueness — a manifest validity rule —
/// holds by construction and the generator spends its budget on
/// types and flags, where the diff logic lives.
fn manifest() -> impl Strategy<Value = SchemaManifest> {
    proptest::collection::vec(proptest::collection::vec(column_spec(), 1..=4), 1..=3).prop_map(
        |tables| SchemaManifest {
            version: MANIFEST_VERSION,
            tables: tables
                .into_iter()
                .enumerate()
                .map(|(i, columns)| ManifestTable {
                    name: format!("t{i}"),
                    columns: columns
                        .iter()
                        .enumerate()
                        .map(|(j, spec)| {
                            // At most one primary key per table: only
                            // the first column may carry the flag.
                            ManifestColumn::new(format!("c{j}"), spec.0)
                                .with_flags(flags(*spec, j == 0))
                        })
                        .collect(),
                })
                .collect(),
        },
    )
}

/// An independently generated actual schema over the same
/// positional names, so it overlaps the manifest partially:
/// missing/extra tables and columns, type and flag drift all
/// occur. Actual schemas may be empty and may carry composite
/// primary keys, unlike manifests.
fn actual_schema() -> impl Strategy<Value = ActualSchema> {
    (
        proptest::sample::select(vec!["public", "app", "tenant_1"]),
        proptest::collection::vec(proptest::collection::vec(column_spec(), 0..=4), 0..=4),
    )
        .prop_map(|(schema, tables)| ActualSchema {
            schema: schema.to_owned(),
            tables: tables
                .into_iter()
                .enumerate()
                .map(|(i, columns)| ActualTable {
                    name: format!("t{i}"),
                    columns: columns
                        .iter()
                        .enumerate()
                        .map(|(j, spec)| {
                            ActualColumn::new(format!("c{j}"), spec.0, column_type_label(spec.0))
                                .with_flags(flags(*spec, true))
                        })
                        .collect(),
                })
                .collect(),
        })
}

/// The actual schema that matches `manifest` exactly: same
/// tables, columns, types and flags.
fn matching_actual(manifest: &SchemaManifest) -> ActualSchema {
    ActualSchema {
        schema: "public".to_owned(),
        tables: manifest
            .tables
            .iter()
            .map(|table| ActualTable {
                name: table.name.clone(),
                columns: table
                    .columns
                    .iter()
                    .map(|column| {
                        ActualColumn::new(
                            column.name.clone(),
                            column.ty,
                            column_type_label(column.ty),
                        )
                        .with_flags(column.flags)
                    })
                    .collect(),
            })
            .collect(),
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_diff_of_matching_schema_is_empty(manifest in manifest()) {
        let report = diff_schema(&manifest, &matching_actual(&manifest)).unwrap();
        prop_assert!(report.findings.is_empty(), "{report:?}");
        prop_assert!(!report.has_errors());
        prop_assert_eq!(report.exit_code(), 0);
        prop_assert_eq!(report.tables_checked, manifest.tables.len());
    }

    #[test]
    fn prop_diff_is_deterministic(
        manifest in manifest(),
        actual in actual_schema(),
    ) {
        let first = diff_schema(&manifest, &actual).unwrap();
        let second = diff_schema(&manifest, &actual).unwrap();
        prop_assert_eq!(&first, &second);
        prop_assert_eq!(first.render_text(), second.render_text());
        prop_assert_eq!(first.to_json(), second.to_json());
        prop_assert_eq!(first.tables_checked, manifest.tables.len());
        // Exit code is exactly "any error-severity finding".
        prop_assert_eq!(first.exit_code(), i32::from(first.has_errors()));
    }

    #[test]
    fn prop_diff_extra_tables_are_info_only(
        manifest in manifest(),
        extra_count in 1_usize..=3,
    ) {
        let mut actual = matching_actual(&manifest);
        for i in 0..extra_count {
            actual.tables.push(ActualTable {
                name: format!("extra_{i}"),
                columns: vec![],
            });
        }
        let report = diff_schema(&manifest, &actual).unwrap();
        prop_assert_eq!(report.findings.len(), extra_count);
        prop_assert!(
            report
                .findings
                .iter()
                .all(|finding| finding.kind == DriftKind::ExtraTable
                    && finding.severity == DriftSeverity::Info),
            "{report:?}"
        );
        prop_assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn prop_manifest_json_round_trip(manifest in manifest()) {
        let parsed = SchemaManifest::from_json(&manifest.to_json()).unwrap();
        prop_assert_eq!(parsed, manifest);
    }

    #[test]
    fn prop_manifest_from_json_arbitrary_text_never_panics(
        text in proptest::collection::vec(any::<char>(), 0..=500)
            .prop_map(|chars| chars.into_iter().collect::<String>()),
    ) {
        match SchemaManifest::from_json(&text) {
            Ok(parsed) => {
                // Anything accepted is valid and round-trips.
                prop_assert!(parsed.validate().is_ok());
                prop_assert_eq!(
                    SchemaManifest::from_json(&parsed.to_json()).unwrap(),
                    parsed
                );
            }
            Err(error) => {
                prop_assert!(
                    matches!(error, Error::InvalidConfig { .. }),
                    "{error:?}"
                );
            }
        }
    }
}

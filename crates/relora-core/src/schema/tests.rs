use super::*;
use crate::meta::ColumnFlags;
use crate::value::ArrayElementType;

mod property;

fn manifest_column(name: &str, ty: ColumnType) -> ManifestColumn {
    ManifestColumn::new(name, ty)
}

fn users_manifest() -> SchemaManifest {
    let mut id = manifest_column("id", ColumnType::I64);
    id.flags = id.flags.union(ColumnFlags::PRIMARY_KEY);
    id.flags = id.flags.union(ColumnFlags::GENERATED);
    let mut email = manifest_column("email", ColumnType::Text);
    email.flags = email.flags.union(ColumnFlags::UNIQUE);
    let mut bio = manifest_column("bio", ColumnType::Text);
    bio.flags = bio.flags.union(ColumnFlags::NULLABLE);
    SchemaManifest {
        version: MANIFEST_VERSION,
        tables: vec![ManifestTable {
            name: "users".to_owned(),
            columns: vec![id, email, bio],
        }],
    }
}

fn actual_column(name: &str, ty: ColumnType, pg_type: &str) -> ActualColumn {
    ActualColumn::new(name, ty, pg_type)
}

fn matching_actual() -> ActualSchema {
    let mut id = actual_column("id", ColumnType::I64, "bigint");
    id.flags = id.flags.union(ColumnFlags::PRIMARY_KEY);
    id.flags = id.flags.union(ColumnFlags::GENERATED);
    id.flags = id.flags.union(ColumnFlags::HAS_DEFAULT);
    let mut email = actual_column("email", ColumnType::Text, "character varying(255)");
    email.flags = email.flags.union(ColumnFlags::UNIQUE);
    let mut bio = actual_column("bio", ColumnType::Text, "text");
    bio.flags = bio.flags.union(ColumnFlags::NULLABLE);
    ActualSchema {
        schema: "public".to_owned(),
        tables: vec![ActualTable {
            name: "users".to_owned(),
            columns: vec![id, email, bio],
        }],
    }
}

fn kinds(report: &DriftReport) -> Vec<DriftKind> {
    report.findings.iter().map(|f| f.kind).collect()
}

#[test]
fn matching_schema_has_no_findings() {
    let report = diff_schema(&users_manifest(), &matching_actual()).unwrap();
    assert!(report.findings.is_empty(), "{report:?}");
    assert!(!report.has_errors());
    assert_eq!(report.exit_code(), 0);
    assert!(report.render_text().contains("ok: 1 table(s)"));
    let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["schema"], "public");
    assert_eq!(json["findings"].as_array().unwrap().len(), 0);
}

#[test]
fn missing_table_is_error_without_cascade() {
    let actual = ActualSchema {
        schema: "public".to_owned(),
        tables: vec![],
    };
    let report = diff_schema(&users_manifest(), &actual).unwrap();
    assert_eq!(kinds(&report), [DriftKind::MissingTable]);
    assert_eq!(report.exit_code(), 1);
}

#[test]
fn extra_table_is_info_only() {
    let mut actual = matching_actual();
    actual.tables.push(ActualTable {
        name: "_relora_migrations".to_owned(),
        columns: vec![],
    });
    let report = diff_schema(&users_manifest(), &actual).unwrap();
    assert_eq!(kinds(&report), [DriftKind::ExtraTable]);
    assert_eq!(report.findings[0].severity, DriftSeverity::Info);
    assert_eq!(report.exit_code(), 0);
}

#[test]
fn column_drift_kinds() {
    let mut actual = matching_actual();
    // email: wrong type, nullable, unique dropped.
    actual.tables[0].columns[1].ty = ColumnType::I32;
    actual.tables[0].columns[1].pg_type = "integer".to_owned();
    actual.tables[0].columns[1].flags = actual.tables[0].columns[1]
        .flags
        .union(ColumnFlags::NULLABLE);
    actual.tables[0].columns[1].flags = actual.tables[0].columns[1]
        .flags
        .without(ColumnFlags::UNIQUE);
    // bio: NOT NULL in DB, nullable in model.
    actual.tables[0].columns[2].flags = actual.tables[0].columns[2]
        .flags
        .without(ColumnFlags::NULLABLE);
    // id: no longer generated/defaulted.
    actual.tables[0].columns[0].flags = actual.tables[0].columns[0]
        .flags
        .without(ColumnFlags::GENERATED);
    actual.tables[0].columns[0].flags = actual.tables[0].columns[0]
        .flags
        .without(ColumnFlags::HAS_DEFAULT);
    // extra column.
    actual.tables[0]
        .columns
        .push(actual_column("legacy", ColumnType::Text, "text"));
    let report = diff_schema(&users_manifest(), &actual).unwrap();
    assert_eq!(
        kinds(&report),
        [
            DriftKind::GeneratedMissing,
            DriftKind::TypeMismatch,
            DriftKind::NullabilityMismatch,
            DriftKind::UniqueMissing,
            DriftKind::NullabilityMismatch,
            DriftKind::ExtraColumn,
        ]
    );
    assert!(report.has_errors());
    assert_eq!(report.exit_code(), 1);
    let text = report.render_text();
    assert!(text.contains("users.email has type integer"), "{text}");
    assert!(text.contains("drift: 6 error(s), 0 warning(s)"), "{text}");
    let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(json["ok"], false);
    assert_eq!(json["findings"][1]["kind"], "type_mismatch");
    assert_eq!(json["findings"][1]["column"], "email");
    assert_eq!(json["findings"][5]["severity"], "error");
}

#[test]
fn missing_column_and_pk_mismatch() {
    let mut actual = matching_actual();
    actual.tables[0].columns.remove(0); // id gone
    actual.tables[0].columns[0].flags = actual.tables[0].columns[0]
        .flags
        .union(ColumnFlags::PRIMARY_KEY); // email is PK now
    let report = diff_schema(&users_manifest(), &actual).unwrap();
    assert_eq!(
        kinds(&report),
        [DriftKind::MissingColumn, DriftKind::PrimaryKeyMismatch]
    );
    assert!(
        report.findings[1]
            .message
            .contains("primary key is (email) but the model expects (id)")
    );
}

#[test]
fn pk_column_satisfies_unique_and_default_warning() {
    let mut manifest = users_manifest();
    manifest.tables[0].columns[1].flags = manifest.tables[0].columns[1]
        .flags
        .union(ColumnFlags::HAS_DEFAULT);
    let mut actual = matching_actual();
    actual.tables[0].columns[1].flags = actual.tables[0].columns[1]
        .flags
        .without(ColumnFlags::UNIQUE);
    actual.tables[0].columns[1].flags = actual.tables[0].columns[1]
        .flags
        .union(ColumnFlags::PRIMARY_KEY);
    actual.tables[0].columns[0].flags = actual.tables[0].columns[0]
        .flags
        .without(ColumnFlags::PRIMARY_KEY);
    // Unique satisfied by PK; default missing on a NOT NULL
    // column escalates to error (inserts omitting it fail).
    // (PK mismatch also fires, which is correct here.)
    let report = diff_schema(&manifest, &actual).unwrap();
    assert_eq!(
        kinds(&report),
        [DriftKind::DefaultMissing, DriftKind::PrimaryKeyMismatch]
    );
    assert_eq!(report.findings[0].severity, DriftSeverity::Error);
}

#[test]
fn unknown_model_type_skips_type_check() {
    let mut manifest = users_manifest();
    manifest.tables[0].columns[1].ty = ColumnType::Unknown;
    let mut actual = matching_actual();
    actual.tables[0].columns[1].ty = ColumnType::Unknown;
    actual.tables[0].columns[1].pg_type = "numeric(10,2)".to_owned();
    let report = diff_schema(&manifest, &actual).unwrap();
    assert!(report.findings.is_empty(), "{report:?}");
}

#[test]
fn manifest_json_round_trip() {
    let mut manifest = users_manifest();
    manifest.tables[0].columns.push(
        ManifestColumn::new("tags", ColumnType::Array(ArrayElementType::Uuid))
            .with_flags(ColumnFlags::NULLABLE | ColumnFlags::HAS_DEFAULT),
    );
    let json = manifest.to_json();
    assert!(json.contains("\"array<uuid>\""), "{json}");
    let parsed = SchemaManifest::from_json(&json).unwrap();
    assert_eq!(parsed, manifest);
}

#[test]
fn manifest_json_omitted_flags_default_false() {
    let parsed = SchemaManifest::from_json(
        r#"{"version":1,"tables":[{"name":"t","columns":[
            {"name":"id","type":"i64","primary_key":true}]}]}"#,
    )
    .unwrap();
    let column = &parsed.tables[0].columns[0];
    assert!(column.primary_key());
    assert!(!column.nullable() && !column.unique() && !column.generated());
}

#[test]
fn manifest_json_rejects_bad_input() {
    for bad in [
        "not json",
        r#"{"version":2,"tables":[]}"#,
        r#"{"version":1,"tables":[]}"#, // empty manifest
        r#"{"version":1,"tables":[],"extra":1}"#,
        r#"{"tables":[{"name":"t","columns":[{"name":"id","type":"i64"}]}]}"#,
        r#"{"version":1,"tables":[{"name":"t","columns":[{"name":"id","type":"money"}]}]}"#,
        r#"{"version":1,"tables":[{"name":"t","columns":[{"name":"id","type":"array<money>"}]}]}"#,
        r#"{"version":1,"tables":[{"name":"t","columns":[{"name":"id","type":"i64","uniq":true}]}]}"#,
        // duplicate table
        r#"{"version":1,"tables":[
            {"name":"t","columns":[{"name":"id","type":"i64"}]},
            {"name":"t","columns":[{"name":"id","type":"i64"}]}]}"#,
        // duplicate column
        r#"{"version":1,"tables":[{"name":"t","columns":[
            {"name":"id","type":"i64"},{"name":"id","type":"text"}]}]}"#,
        // composite pk
        r#"{"version":1,"tables":[{"name":"t","columns":[
            {"name":"a","type":"i64","primary_key":true},
            {"name":"b","type":"i64","primary_key":true}]}]}"#,
        // flag not boolean
        r#"{"version":1,"tables":[{"name":"t","columns":[
            {"name":"id","type":"i64","unique":"yes"}]}]}"#,
    ] {
        assert!(
            SchemaManifest::from_json(bad).is_err(),
            "expected error for {bad}"
        );
    }
}

#[test]
fn builder_from_table_meta() {
    const COLUMNS: &[ColumnMeta] = &[
        ColumnMeta::with_type(
            "id",
            "id",
            ColumnFlags::PRIMARY_KEY.union(ColumnFlags::GENERATED),
            ColumnType::I64,
        ),
        ColumnMeta::with_type(
            "email_address",
            "email",
            ColumnFlags::UNIQUE,
            ColumnType::Text,
        ),
    ];
    let manifest = SchemaManifest::builder()
        .table(TableMeta {
            name: "users",
            columns: COLUMNS,
        })
        .build()
        .unwrap();
    assert_eq!(manifest.tables[0].columns[1].name, "email_address");
    assert!(manifest.tables[0].columns[1].unique());
    assert!(manifest.tables[0].columns[0].generated());
    // Empty builder and duplicate tables are errors.
    assert!(SchemaManifest::builder().build().is_err());
    let dup = SchemaManifest::builder()
        .table(TableMeta {
            name: "users",
            columns: COLUMNS,
        })
        .table(TableMeta {
            name: "users",
            columns: COLUMNS,
        })
        .build();
    assert!(dup.is_err());
}

/// Regression (audit MEDIUM): `diff_schema` validates the
/// manifest — an empty/hand-built invalid manifest errors
/// instead of producing a clean report.
#[test]
fn diff_schema_rejects_invalid_manifest() {
    for manifest in [
        SchemaManifest {
            version: MANIFEST_VERSION,
            tables: vec![],
        },
        SchemaManifest {
            version: 99,
            tables: vec![ManifestTable {
                name: "users".to_owned(),
                columns: vec![manifest_column("id", ColumnType::I64)],
            }],
        },
        SchemaManifest {
            version: MANIFEST_VERSION,
            tables: vec![ManifestTable {
                name: "users".to_owned(),
                columns: vec![],
            }],
        },
    ] {
        let err = diff_schema(&manifest, &matching_actual()).unwrap_err();
        assert!(
            matches!(err, crate::error::Error::InvalidConfig { .. }),
            "{err:?}"
        );
    }
}

/// Regression (audit MEDIUM): extra/default/generated drift
/// escalates to error exactly when model inserts would fail
/// (actual column NOT NULL, no default, not generated);
/// nullable or defaulted variants stay warnings.
#[test]
fn omitted_column_drift_severity_escalates_only_when_inserts_break() {
    // Extra columns: NOT NULL no-default -> error; nullable
    // and defaulted -> warning.
    let mut actual = matching_actual();
    actual.tables[0]
        .columns
        .push(actual_column("required_extra", ColumnType::Text, "text"));
    let mut nullable_extra = actual_column("nullable_extra", ColumnType::Text, "text");
    nullable_extra.flags = nullable_extra.flags.union(ColumnFlags::NULLABLE);
    actual.tables[0].columns.push(nullable_extra);
    let mut defaulted_extra = actual_column("defaulted_extra", ColumnType::Text, "text");
    defaulted_extra.flags = defaulted_extra.flags.union(ColumnFlags::HAS_DEFAULT);
    actual.tables[0].columns.push(defaulted_extra);
    let mut generated_extra = actual_column("generated_extra", ColumnType::I64, "bigint");
    generated_extra.flags = generated_extra.flags.union(ColumnFlags::GENERATED);
    actual.tables[0].columns.push(generated_extra);
    let report = diff_schema(&users_manifest(), &actual).unwrap();
    let severities: Vec<DriftSeverity> = report.findings.iter().map(|f| f.severity).collect();
    assert_eq!(
        severities,
        [
            DriftSeverity::Error,
            DriftSeverity::Warning,
            DriftSeverity::Warning,
            DriftSeverity::Warning
        ],
        "{report:?}"
    );
    assert_eq!(report.exit_code(), 1);
    assert!(
        report.findings[0].message.contains("inserts"),
        "{}",
        report.findings[0].message
    );

    // Generated missing on a nullable column stays a warning
    // (insert stores NULL; the model field is Option here so
    // no nullability error either).
    let mut manifest = users_manifest();
    manifest.tables[0].columns[2].flags = manifest.tables[0].columns[2]
        .flags
        .union(ColumnFlags::GENERATED);
    let report = diff_schema(&manifest, &matching_actual()).unwrap();
    assert_eq!(kinds(&report), [DriftKind::GeneratedMissing]);
    assert_eq!(report.findings[0].severity, DriftSeverity::Warning);
    assert_eq!(report.exit_code(), 0);

    // Default missing on a nullable column stays a warning.
    let mut manifest = users_manifest();
    manifest.tables[0].columns[2].flags = manifest.tables[0].columns[2]
        .flags
        .union(ColumnFlags::HAS_DEFAULT);
    let report = diff_schema(&manifest, &matching_actual()).unwrap();
    assert_eq!(kinds(&report), [DriftKind::DefaultMissing]);
    assert_eq!(report.findings[0].severity, DriftSeverity::Warning);
}

/// Regression (audit LOW): oversized manifest JSON is
/// rejected before parsing.
#[test]
fn manifest_json_size_cap() {
    let oversized = " ".repeat(MAX_MANIFEST_BYTES + 1);
    let err = SchemaManifest::from_json(&oversized).unwrap_err();
    assert!(err.to_string().contains("limit"), "{err}");
}

/// Regression (audit LOW): duplicate JSON object keys are
/// rejected at every level instead of `serde_json`'s silent
/// last-wins, including escape-disguised duplicates.
#[test]
fn manifest_json_rejects_duplicate_keys() {
    for bad in [
        // root
        r#"{"version":1,"version":1,"tables":[{"name":"t","columns":[{"name":"id","type":"i64"}]}]}"#,
        // table
        r#"{"version":1,"tables":[{"name":"t","name":"u","columns":[{"name":"id","type":"i64"}]}]}"#,
        // column
        r#"{"version":1,"tables":[{"name":"t","columns":[{"name":"id","type":"i64","type":"text"}]}]}"#,
        // escape-disguised: "name" vs "\u006eame"
        "{\"version\":1,\"tables\":[{\"name\":\"t\",\"\\u006eame\":\"u\",\"columns\":[{\"name\":\"id\",\"type\":\"i64\"}]}]}",
    ] {
        let err = SchemaManifest::from_json(bad).unwrap_err();
        assert!(err.to_string().contains("duplicate"), "{bad}: {err}");
    }
    // Same key in *different* objects is fine.
    assert!(
        SchemaManifest::from_json(
            r#"{"version":1,"tables":[
                {"name":"t","columns":[{"name":"id","type":"i64"}]},
                {"name":"u","columns":[{"name":"id","type":"i64"}]}]}"#
        )
        .is_ok()
    );
}

/// Regression (audit LOW): manifest names with control
/// characters (newline injection into reports/logs) are
/// rejected, without echoing the name; unknown keys/type
/// labels are not echoed either.
#[test]
fn manifest_names_reject_control_characters() {
    for bad in [
        "{\"version\":1,\"tables\":[{\"name\":\"t\\nerror: fake\",\"columns\":[{\"name\":\"id\",\"type\":\"i64\"}]}]}",
        "{\"version\":1,\"tables\":[{\"name\":\"t\",\"columns\":[{\"name\":\"id\\r\",\"type\":\"i64\"}]}]}",
        "{\"version\":1,\"tables\":[{\"name\":\"t\",\"columns\":[{\"name\":\"i\\td\",\"type\":\"i64\"}]}]}",
        "{\"version\":1,\"tables\":[{\"name\":\"t\\u0000\",\"columns\":[{\"name\":\"id\",\"type\":\"i64\"}]}]}",
    ] {
        let err = SchemaManifest::from_json(bad).unwrap_err();
        assert!(err.to_string().contains("control"), "{bad}: {err}");
        assert!(!err.to_string().contains('\n'), "{err}");
    }
    // Direct construction + validate/diff reject too.
    let manifest = SchemaManifest {
        version: MANIFEST_VERSION,
        tables: vec![ManifestTable {
            name: "users\nerror: fake".to_owned(),
            columns: vec![manifest_column("id", ColumnType::I64)],
        }],
    };
    assert!(manifest.validate().is_err());
    assert!(diff_schema(&manifest, &matching_actual()).is_err());
    // Unknown key / type label content is not echoed.
    let err =
        SchemaManifest::from_json("{\"version\":1,\"tables\":[],\"evil\\nkey\":1}").unwrap_err();
    assert!(!err.to_string().contains("evil"), "{err}");
    let err = SchemaManifest::from_json(
        "{\"version\":1,\"tables\":[{\"name\":\"t\",\"columns\":[{\"name\":\"id\",\"type\":\"x\\ny\"}]}]}",
    )
    .unwrap_err();
    assert!(!err.to_string().contains('\n'), "{err}");
}

/// Actual (database-side) names with newlines cannot inject
/// report lines: `render_text` escapes control characters.
#[test]
fn render_text_escapes_control_characters() {
    let mut actual = matching_actual();
    actual.tables.push(ActualTable {
        name: "extra\nerror: fake drift".to_owned(),
        columns: vec![],
    });
    actual.schema = "pub\nlic".to_owned();
    let report = diff_schema(&users_manifest(), &actual).unwrap();
    let text = report.render_text();
    assert!(!text.contains("extra\nerror"), "{text}");
    assert!(text.contains("extra\\nerror: fake drift"), "{text}");
    assert!(text.contains("pub\\nlic"), "{text}");
    // Exactly one line per finding plus the summary.
    assert_eq!(text.lines().count(), report.findings.len() + 1, "{text}");
}

/// Validation/diff stay correct (and hash-indexed) on a
/// large manifest: duplicates still caught at the end.
#[test]
fn large_manifest_validation_and_diff() {
    let tables: Vec<ManifestTable> = (0..500)
        .map(|i| ManifestTable {
            name: format!("table_{i}"),
            columns: (0..20)
                .map(|j| manifest_column(&format!("col_{j}"), ColumnType::I64))
                .collect(),
        })
        .collect();
    let manifest = SchemaManifest {
        version: MANIFEST_VERSION,
        tables,
    };
    assert!(manifest.validate().is_ok());
    let actual = ActualSchema {
        schema: "public".to_owned(),
        tables: manifest
            .tables
            .iter()
            .map(|t| ActualTable {
                name: t.name.clone(),
                columns: t
                    .columns
                    .iter()
                    .map(|c| {
                        let mut col = actual_column(&c.name, ColumnType::I64, "bigint");
                        col.flags = col.flags.union(ColumnFlags::NULLABLE);
                        col
                    })
                    .collect(),
            })
            .collect(),
    };
    // Nullable actual vs NOT NULL model: one finding per column.
    let report = diff_schema(&manifest, &actual).unwrap();
    assert_eq!(report.findings.len(), 500 * 20);
    assert!(
        report
            .findings
            .iter()
            .all(|f| f.kind == DriftKind::NullabilityMismatch)
    );
    let mut dup = manifest.clone();
    dup.tables.push(dup.tables[0].clone());
    assert!(dup.validate().is_err());
}

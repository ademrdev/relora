//! Phase 4.4 `relora check` integration tests against a real
//! Postgres, gated by `RELORA_TEST_DATABASE_URL` (no-op pass
//! without it; CI provides a database): introspection, type
//! mapping, and drift scenarios in throwaway schemas.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora_core::{
    ArrayElementType, AssertSqlSafe, ColumnFlags, ColumnType, DriftKind, ManifestColumn,
    ManifestTable, SchemaManifest,
};
use relora_postgres::{Database, check_schema, introspect_schema};

fn url() -> Option<String> {
    std::env::var("RELORA_TEST_DATABASE_URL").ok()
}

fn schema_name(suffix: &str) -> String {
    format!("relora_check_{suffix}_{}", std::process::id())
}

async fn exec(db: &Database, sql: &str) {
    db.raw_execute(AssertSqlSafe(sql), vec![]).await.unwrap();
}

async fn fresh_schema(db: &Database, schema: &str) {
    exec(db, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE")).await;
    exec(db, &format!("CREATE SCHEMA {schema}")).await;
}

async fn drop_schema(db: &Database, schema: &str) {
    exec(db, &format!("DROP SCHEMA IF EXISTS {schema} CASCADE")).await;
}

fn column(name: &str, ty: ColumnType) -> ManifestColumn {
    ManifestColumn::new(name, ty)
}

fn users_manifest() -> SchemaManifest {
    let mut id = column("id", ColumnType::I64);
    id.flags = id.flags.union(ColumnFlags::PRIMARY_KEY);
    id.flags = id.flags.union(ColumnFlags::GENERATED);
    let mut email = column("email", ColumnType::Text);
    email.flags = email.flags.union(ColumnFlags::UNIQUE);
    let mut bio = column("bio", ColumnType::Text);
    bio.flags = bio.flags.union(ColumnFlags::NULLABLE);
    let mut age = column("age", ColumnType::I32);
    age.flags = age.flags.union(ColumnFlags::HAS_DEFAULT);
    let mut created = column("created_at", ColumnType::Timestamp);
    created.flags = created.flags.union(ColumnFlags::HAS_DEFAULT);
    SchemaManifest {
        version: 1,
        tables: vec![ManifestTable {
            name: "users".to_owned(),
            columns: vec![
                id,
                email,
                bio,
                age,
                column("score", ColumnType::F64),
                column("ratio", ColumnType::F32),
                column("active", ColumnType::Bool),
                column("uid", ColumnType::Uuid),
                column("avatar", ColumnType::Bytes),
                created,
                column("born", ColumnType::Date),
                column("alarm", ColumnType::Time),
                column("prefs", ColumnType::Json),
                column("tags", ColumnType::Array(ArrayElementType::Text)),
                column("nums", ColumnType::Array(ArrayElementType::I64)),
                column("uids", ColumnType::Array(ArrayElementType::Uuid)),
            ],
        }],
    }
}

#[tokio::test]
async fn matching_schema_passes_with_extra_table_info() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let schema = schema_name("match");
    fresh_schema(&db, &schema).await;
    exec(
        &db,
        &format!(
            "CREATE TABLE {schema}.users (\
                 id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
                 email VARCHAR(255) NOT NULL, \
                 bio TEXT, \
                 age INTEGER NOT NULL DEFAULT 0, \
                 score DOUBLE PRECISION NOT NULL, \
                 ratio REAL NOT NULL, \
                 active BOOLEAN NOT NULL, \
                 uid UUID NOT NULL, \
                 avatar BYTEA NOT NULL, \
                 created_at TIMESTAMPTZ NOT NULL DEFAULT now(), \
                 born DATE NOT NULL, \
                 alarm TIME NOT NULL, \
                 prefs JSONB NOT NULL, \
                 tags TEXT[] NOT NULL, \
                 nums BIGINT[] NOT NULL, \
                 uids UUID[] NOT NULL)"
        ),
    )
    .await;
    exec(
        &db,
        &format!("CREATE UNIQUE INDEX users_email_key ON {schema}.users (email)"),
    )
    .await;
    exec(
        &db,
        &format!("CREATE TABLE {schema}.audit_log (id BIGINT PRIMARY KEY)"),
    )
    .await;

    let actual = introspect_schema(&db, &schema).await.unwrap();
    let users = actual.tables.iter().find(|t| t.name == "users").unwrap();
    let id = &users.columns[0];
    assert!(
        id.primary_key() && id.generated() && id.has_default(),
        "{id:?}"
    );
    assert!(users.columns[1].unique(), "{:?}", users.columns[1]);

    let report = check_schema(&db, &users_manifest(), &schema).await.unwrap();
    assert!(!report.has_errors(), "{}", report.render_text());
    assert_eq!(report.exit_code(), 0);
    assert_eq!(report.findings.len(), 1, "{}", report.render_text());
    assert_eq!(report.findings[0].kind, DriftKind::ExtraTable);

    drop_schema(&db, &schema).await;
}

#[tokio::test]
async fn drifted_schema_reports_each_kind() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let schema = schema_name("drift");
    fresh_schema(&db, &schema).await;
    // id: INTEGER not BIGINT, not generated; email nullable,
    // only a partial unique index; most columns missing; one
    // extra column. comments: composite PK. posts: absent.
    exec(
        &db,
        &format!(
            "CREATE TABLE {schema}.users (\
                 id INTEGER PRIMARY KEY, email TEXT, legacy TEXT)"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "CREATE UNIQUE INDEX users_email_partial \
             ON {schema}.users (email) WHERE email IS NOT NULL"
        ),
    )
    .await;
    exec(
        &db,
        &format!(
            "CREATE TABLE {schema}.comments (\
                 post_id BIGINT NOT NULL, id BIGINT NOT NULL, \
                 PRIMARY KEY (post_id, id))"
        ),
    )
    .await;

    let mut manifest = users_manifest();
    let mut comment_id = column("id", ColumnType::I64);
    comment_id.flags = comment_id.flags.union(ColumnFlags::PRIMARY_KEY);
    manifest.tables.push(ManifestTable {
        name: "comments".to_owned(),
        columns: vec![comment_id],
    });
    let mut post_id = column("id", ColumnType::I64);
    post_id.flags = post_id.flags.union(ColumnFlags::PRIMARY_KEY);
    manifest.tables.push(ManifestTable {
        name: "posts".to_owned(),
        columns: vec![post_id],
    });

    let report = check_schema(&db, &manifest, &schema).await.unwrap();
    assert!(report.has_errors(), "{}", report.render_text());
    assert_eq!(report.exit_code(), 1);
    let kinds: Vec<DriftKind> = report.findings.iter().map(|f| f.kind).collect();
    for expected in [
        DriftKind::TypeMismatch,        // users.id integer vs i64
        DriftKind::GeneratedMissing,    // users.id not identity/default
        DriftKind::NullabilityMismatch, // users.email nullable
        DriftKind::UniqueMissing,       // partial index does not count
        DriftKind::MissingColumn,       // users.bio etc.
        DriftKind::ExtraColumn,         // users.legacy
        DriftKind::PrimaryKeyMismatch,  // comments composite PK
        DriftKind::MissingTable,        // posts
    ] {
        assert!(
            kinds.contains(&expected),
            "missing {expected:?} in:\n{}",
            report.render_text()
        );
    }
    let json: serde_json::Value = serde_json::from_str(&report.to_json()).unwrap();
    assert_eq!(json["ok"], false);
    assert_eq!(json["schema"], schema);

    drop_schema(&db, &schema).await;
}

#[tokio::test]
async fn unknown_or_empty_schema_is_an_error() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let missing = schema_name("nope");
    let err = check_schema(&db, &users_manifest(), &missing)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("does not exist"), "{err}");
    assert!(introspect_schema(&db, "").await.is_err());
}

/// Regression (audit MEDIUM): domains resolve recursively,
/// and a domain's NOT NULL / default is inherited by the
/// column. Domain-over-domain over bigint, a NOT NULL
/// domain, a defaulted domain, and an array of a domain.
#[tokio::test]
async fn domain_types_resolve_recursively_with_not_null_and_default() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let schema = schema_name("domains");
    fresh_schema(&db, &schema).await;
    for statement in [
        format!("CREATE DOMAIN {schema}.inner_id AS BIGINT"),
        format!("CREATE DOMAIN {schema}.outer_id AS {schema}.inner_id"),
        format!("CREATE DOMAIN {schema}.required_text AS TEXT NOT NULL"),
        format!("CREATE DOMAIN {schema}.defaulted_int AS INTEGER DEFAULT 7"),
        format!("CREATE DOMAIN {schema}.score AS BIGINT"),
        format!(
            "CREATE TABLE {schema}.things (\
                 id {schema}.outer_id PRIMARY KEY, \
                 name {schema}.required_text, \
                 level {schema}.defaulted_int NOT NULL, \
                 scores {schema}.score[] NOT NULL)"
        ),
    ] {
        exec(&db, &statement).await;
    }

    let actual = introspect_schema(&db, &schema).await.unwrap();
    let things = actual.tables.iter().find(|t| t.name == "things").unwrap();
    let by_name = |name: &str| things.columns.iter().find(|c| c.name == name).unwrap();
    // Recursive resolution: outer -> inner -> bigint.
    assert_eq!(by_name("id").ty, ColumnType::I64, "{:?}", by_name("id"));
    assert!(!by_name("id").nullable());
    // Domain NOT NULL makes the column non-nullable even
    // though attnotnull is false.
    assert_eq!(by_name("name").ty, ColumnType::Text);
    assert!(!by_name("name").nullable(), "{:?}", by_name("name"));
    // Domain default counts as a column default.
    assert!(by_name("level").has_default(), "{:?}", by_name("level"));
    // Array of a domain resolves the element type.
    assert_eq!(
        by_name("scores").ty,
        ColumnType::Array(ArrayElementType::I64),
        "{:?}",
        by_name("scores")
    );

    // A manifest expecting exactly this passes cleanly.
    let mut id = column("id", ColumnType::I64);
    id.flags = id.flags.union(ColumnFlags::PRIMARY_KEY);
    let mut level = column("level", ColumnType::I32);
    level.flags = level.flags.union(ColumnFlags::HAS_DEFAULT);
    let manifest = SchemaManifest {
        version: 1,
        tables: vec![ManifestTable {
            name: "things".to_owned(),
            columns: vec![
                id,
                column("name", ColumnType::Text),
                level,
                column("scores", ColumnType::Array(ArrayElementType::I64)),
            ],
        }],
    };
    let report = check_schema(&db, &manifest, &schema).await.unwrap();
    assert!(report.findings.is_empty(), "{}", report.render_text());

    drop_schema(&db, &schema).await;
}

/// Regression (audit MEDIUM): a user-schema type shadowing
/// a builtin name must not check as the builtin — scalar
/// or array element. `app."int8"` is an enum, not bigint.
#[tokio::test]
async fn shadow_types_do_not_check_as_builtins() {
    let Some(url) = url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let schema = schema_name("shadow");
    fresh_schema(&db, &schema).await;
    for statement in [
        format!("CREATE TYPE {schema}.\"int8\" AS ENUM ('a', 'b')"),
        format!("CREATE TYPE {schema}.\"text\" AS ENUM ('x', 'y')"),
        format!(
            "CREATE TABLE {schema}.things (\
                 id {schema}.\"int8\" NOT NULL, \
                 name {schema}.\"text\" NOT NULL, \
                 scores {schema}.\"int8\"[] NOT NULL, \
                 real_id BIGINT NOT NULL, \
                 real_scores BIGINT[] NOT NULL)"
        ),
    ] {
        exec(&db, &statement).await;
    }

    let actual = introspect_schema(&db, &schema).await.unwrap();
    let things = actual.tables.iter().find(|t| t.name == "things").unwrap();
    let by_name = |name: &str| things.columns.iter().find(|c| c.name == name).unwrap();
    assert_eq!(by_name("id").ty, ColumnType::Unknown, "{:?}", by_name("id"));
    assert_eq!(
        by_name("name").ty,
        ColumnType::Unknown,
        "{:?}",
        by_name("name")
    );
    assert_eq!(
        by_name("scores").ty,
        ColumnType::Unknown,
        "{:?}",
        by_name("scores")
    );
    // Genuine builtins in the same table still map.
    assert_eq!(by_name("real_id").ty, ColumnType::I64);
    assert_eq!(
        by_name("real_scores").ty,
        ColumnType::Array(ArrayElementType::I64)
    );

    // A manifest expecting the builtin types reports type
    // mismatches for the shadow columns only.
    let manifest = SchemaManifest {
        version: 1,
        tables: vec![ManifestTable {
            name: "things".to_owned(),
            columns: vec![
                column("id", ColumnType::I64),
                column("name", ColumnType::Text),
                column("scores", ColumnType::Array(ArrayElementType::I64)),
                column("real_id", ColumnType::I64),
                column("real_scores", ColumnType::Array(ArrayElementType::I64)),
            ],
        }],
    };
    let report = check_schema(&db, &manifest, &schema).await.unwrap();
    let mismatches: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.kind == DriftKind::TypeMismatch)
        .filter_map(|f| f.column.as_deref())
        .collect();
    assert_eq!(
        mismatches,
        ["id", "name", "scores"],
        "{}",
        report.render_text()
    );
    assert_eq!(report.exit_code(), 1);

    drop_schema(&db, &schema).await;
}

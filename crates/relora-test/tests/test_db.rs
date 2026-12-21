//! `relora-test` against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it): schema
//! isolation, DDL + embedded/dir migrations, factories, recording
//! assertions, rollback, truncate, cleanup, and the safety guard.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(feature = "postgres")]

use relora_core::{AssertSqlSafe, Executor as _, Value};
use relora_macros::Model;
use relora_migrate::{EmbeddedMigration, Migrator};
use relora_postgres::Database;
use relora_test::{
    Error, Factory, RecordingExecutor, Sequence, TestDb, TestDbBuilder, unique_email,
};

/// Factory-backed model used across these tests.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "users", crate = "relora_core")]
pub struct User {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Unique email, varied by the factory.
    #[relora(unique)]
    pub email: String,
    /// Age with a database default.
    #[relora(default)]
    pub age: i32,
}

impl Factory for User {
    fn build(seq: u64) -> NewUser {
        NewUser {
            email: unique_email(seq),
            age: None,
        }
    }
}

const USER_DDL: &[&str] = &[
    "CREATE TABLE users (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
     email TEXT NOT NULL UNIQUE, age INTEGER NOT NULL DEFAULT 18)",
];

fn env_url() -> Option<String> {
    std::env::var("RELORA_TEST_DATABASE_URL")
        .ok()
        .filter(|url| !url.trim().is_empty())
}

/// Database name parsed from a `postgres://…/name` URL, for the
/// guard expectation below.
fn database_name(url: &str) -> &str {
    url.rsplit('/')
        .next()
        .unwrap_or("")
        .split('?')
        .next()
        .unwrap_or("")
}

/// Builder for the harness-designated test instance. When its
/// database name does not contain `test` (e.g. a throwaway local
/// service named `postgres`), the harness designation is the
/// explicit opt-in, so `allow_unsafe` is called here — the guard
/// itself is asserted separately in `guard_matches_database_name`.
fn has_test_token(name: &str) -> bool {
    name.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|segment| {
            segment == "test" || segment.starts_with("test_") || segment.ends_with("_test")
        })
}

fn builder(url: &str) -> TestDbBuilder {
    let builder = TestDb::builder().url(url);
    if has_test_token(database_name(url)) {
        builder
    } else {
        builder.allow_unsafe()
    }
}

async fn user_count(test_db: &TestDb) -> u64 {
    User::query().count(test_db).await.unwrap()
}

#[tokio::test]
async fn schema_isolation_factory_recording_truncate_rollback_cleanup() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let first = builder(&url).setup_with_ddl(USER_DDL).await.unwrap();
    let second = builder(&url).setup_with_ddl(USER_DDL).await.unwrap();
    assert_ne!(first.schema(), second.schema());
    let first_schema = first.schema().to_owned();

    let result = run_isolation(&first, &second).await;
    first.cleanup().await.unwrap();
    second.cleanup().await.unwrap();
    result.unwrap();

    // Cleanup really dropped the schema.
    let admin = Database::connect(&url).await.unwrap();
    let remaining = admin
        .raw_fetch_scalar_i64(
            AssertSqlSafe("SELECT COUNT(*) FROM pg_namespace WHERE nspname = $1"),
            vec![Value::Text(first_schema)],
        )
        .await
        .unwrap();
    assert_eq!(remaining, Some(0));
    admin.close().await;
}

async fn run_isolation(first: &TestDb, second: &TestDb) -> relora_test::Result<()> {
    // Factories insert valid, unique rows; the other schema is empty.
    let seq = Sequence::new();
    let ada = User::create(first, seq.next()).await?;
    let many = User::create_many(first, seq.next(), 2).await?;
    assert_eq!(many.len(), 2);
    assert_ne!(ada.email, many[0].email);
    assert_eq!(ada.age, 18, "database default applied");
    assert_eq!(user_count(first).await, 3);
    assert_eq!(user_count(second).await, 0, "schemas are isolated");

    // Recording executor: SQL only, count + substring assertions.
    let recording = first.recording();
    let found = User::find(&recording, ada.id).await?;
    assert_eq!(found.map(|user| user.email), Some(ada.email.clone()));
    recording.assert_query_count(1);
    recording.assert_sql_contains("SELECT");
    recording.assert_sql_not_contains(&ada.email);
    recording.reset();
    recording.assert_query_count(0);

    // Rollback mode (closure): visible inside, gone afterwards.
    first
        .with_rollback(async |rollback| {
            User::create(rollback, 9_001).await?;
            assert_eq!(User::query().count(rollback).await?, 4);
            Ok(())
        })
        .await?;
    assert_eq!(user_count(first).await, 3, "rollback discarded the row");

    // Rollback mode (manual wrapper), error path still rolls back.
    let err = first
        .with_rollback(async |rollback| {
            User::create(rollback, 9_002).await?;
            Err::<(), _>(Error::InvalidConfig("boom".to_owned()))
        })
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidConfig(_)));
    assert_eq!(user_count(first).await, 3);

    let rollback = first.begin_rollback().await?;
    User::create(&rollback, 9_003).await?;
    rollback.rollback().await?;
    assert_eq!(user_count(first).await, 3);

    // Truncate mode: empties and restarts identity.
    first.truncate(&["users"]).await?;
    assert_eq!(user_count(first).await, 0);
    let again = User::create(first, seq.next()).await?;
    assert_eq!(again.id, 1, "RESTART IDENTITY applied");
    assert!(first.truncate(&[]).await.is_err());
    assert!(first.truncate(&["users; DROP TABLE users"]).await.is_err());
    Ok(())
}

#[tokio::test]
async fn migrations_embedded_and_from_dir_run_in_schema() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let embedded = Migrator::embedded(&[EmbeddedMigration {
        version: 20_261_221_000_000,
        name: "create_users",
        up_sql: "CREATE TABLE users (id BIGINT GENERATED ALWAYS AS IDENTITY \
                 PRIMARY KEY, email TEXT NOT NULL UNIQUE, \
                 age INTEGER NOT NULL DEFAULT 18);",
        down_sql: "DROP TABLE users;",
    }])
    .unwrap();
    let test_db = builder(&url)
        .setup_with_migrations(&embedded)
        .await
        .unwrap();
    let result = async {
        let user = User::create(&test_db, 1).await?;
        assert!(user.id > 0);
        // Tracking table lives in the isolated schema too.
        let applied = test_db
            .database()
            .raw_fetch_scalar_i64(
                AssertSqlSafe("SELECT COUNT(*) FROM _relora_migrations"),
                vec![],
            )
            .await?;
        assert_eq!(applied, Some(1));
        Ok::<(), relora_test::Error>(())
    }
    .await;
    test_db.cleanup().await.unwrap();
    result.unwrap();

    // Filesystem migrations through the same path.
    let dir = std::env::temp_dir().join(format!(
        "relora_test_migrations_{}_{}",
        std::process::id(),
        relora_test::unique_suffix(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("20261221000000_create_users.up.sql"),
        "CREATE TABLE users (id BIGINT GENERATED ALWAYS AS IDENTITY \
         PRIMARY KEY, email TEXT NOT NULL UNIQUE, \
         age INTEGER NOT NULL DEFAULT 18);",
    )
    .unwrap();
    std::fs::write(
        dir.join("20261221000000_create_users.down.sql"),
        "DROP TABLE users;",
    )
    .unwrap();
    let from_dir = Migrator::from_dir(&dir).unwrap();
    let test_db = builder(&url)
        .setup_with_migrations(&from_dir)
        .await
        .unwrap();
    let count = user_count(&test_db).await;
    test_db.cleanup().await.unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn guard_matches_database_name() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    // Without allow_unsafe: test-named databases pass, others are
    // refused before connecting.
    match TestDb::builder().url(&url).setup().await {
        Ok(test_db) => {
            assert!(
                has_test_token(database_name(&url)),
                "guard let a non-test database through"
            );
            test_db.cleanup().await.unwrap();
        }
        Err(err) => {
            assert!(
                matches!(err, Error::UnsafeDatabase { .. }),
                "expected guard refusal, got {err:?}"
            );
            assert!(
                !has_test_token(database_name(&url)),
                "guard refused a test-named database"
            );
        }
    }
}

/// C1 regression: the test pool's `search_path` is the isolated
/// schema only. A same-named table in `public` is invisible to
/// the test database and untouched by its truncate.
#[tokio::test]
async fn public_table_is_invisible_and_untouched() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let public_table = format!("relora_public_probe_{}", std::process::id());
    let admin = Database::connect(&url).await.unwrap();
    let create = format!("CREATE TABLE public.{public_table} (id BIGINT PRIMARY KEY, note TEXT)");
    admin
        .raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();
    let insert = format!("INSERT INTO public.{public_table} VALUES (1, 'keep me')");
    admin
        .raw_execute(AssertSqlSafe(&insert), vec![])
        .await
        .unwrap();

    let result = async {
        let test_db = builder(&url).setup().await.unwrap();
        let inner = async {
            // Unqualified reference must not resolve to public.
            let select = format!("SELECT COUNT(*) FROM {public_table}");
            let err = test_db
                .database()
                .raw_fetch_scalar_i64(AssertSqlSafe(&select), vec![])
                .await
                .unwrap_err();
            assert!(
                matches!(err, relora_core::Error::Database(_)),
                "public table must be invisible, got {err:?}"
            );
            // Truncate is schema-qualified: it errors (no such
            // table in the test schema) instead of truncating
            // the public one.
            assert!(test_db.truncate(&[&public_table]).await.is_err());
            Ok::<(), relora_test::Error>(())
        }
        .await;
        test_db.cleanup().await.unwrap();
        inner
    }
    .await;

    // The public row survived.
    let count_sql = format!("SELECT COUNT(*) FROM public.{public_table}");
    let count = admin
        .raw_fetch_scalar_i64(AssertSqlSafe(&count_sql), vec![])
        .await
        .unwrap();
    let drop = format!("DROP TABLE IF EXISTS public.{public_table}");
    admin
        .raw_execute(AssertSqlSafe(&drop), vec![])
        .await
        .unwrap();
    admin.close().await;
    result.unwrap();
    assert_eq!(count, Some(1), "public table must be untouched");
}

/// H1 regression: asserted raw SQL (e.g. COMMIT) is rejected in
/// rollback mode — directly and through `RecordingExecutor` —
/// while generated builder/Active Record SQL still runs, and
/// the rollback still discards everything.
#[tokio::test]
async fn rollback_rejects_asserted_raw_sql() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let test_db = builder(&url).setup_with_ddl(USER_DDL).await.unwrap();
    let result = async {
        User::create(&test_db, 1).await?;
        let rollback = test_db.begin_rollback().await?;
        // Generated SQL works inside rollback mode.
        User::create(&rollback, 9_101).await?;
        assert_eq!(User::query().count(&rollback).await?, 2);
        // Asserted raw SQL never reaches the connection: COMMIT
        // would break rollback isolation.
        for sql in ["COMMIT", "ROLLBACK", "SELECT 1"] {
            let err = rollback
                .execute(AssertSqlSafe(sql).into(), vec![])
                .await
                .unwrap_err();
            assert!(
                matches!(err, relora_core::Error::InvalidQuery { .. }),
                "{sql}: {err:?}"
            );
            assert!(err.to_string().contains("rollback"), "{err}");
        }
        let err = rollback
            .fetch_rows(AssertSqlSafe("SELECT 1").into(), vec![])
            .await
            .unwrap_err();
        assert!(matches!(err, relora_core::Error::InvalidQuery { .. }));
        // RecordingExecutor<Rollback> inherits the rejection,
        // and generated SQL through it still works.
        let recording = RecordingExecutor::new(rollback);
        let err = recording
            .execute(AssertSqlSafe("COMMIT").into(), vec![])
            .await
            .unwrap_err();
        assert!(matches!(err, relora_core::Error::InvalidQuery { .. }));
        User::create(&recording, 9_102).await?;
        assert_eq!(User::query().count(&recording).await?, 3);
        recording.into_inner().rollback().await?;
        // Everything inside was discarded; COMMIT never ran.
        assert_eq!(user_count(&test_db).await, 1);
        Ok::<(), relora_test::Error>(())
    }
    .await;
    test_db.cleanup().await.unwrap();
    result.unwrap();
}

/// M3 regression: session state set on a pooled connection
/// (`search_path`, `application_name`, temp table, even a raw
/// BEGIN) does not poison the next checkout.
#[tokio::test]
async fn session_state_reset_per_acquire() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    // One connection, so every checkout reuses the same session
    // unless it is discarded.
    let test_db = builder(&url)
        .max_connections(1)
        .setup_with_ddl(USER_DDL)
        .await
        .unwrap();
    let schema = test_db.schema().to_owned();
    let result = async {
        let db = test_db.database();
        User::create(&test_db, 1).await?;
        // Poison the session every way raw SQL can.
        db.raw_execute(AssertSqlSafe("SET search_path TO public"), vec![])
            .await?;
        db.raw_execute(AssertSqlSafe("SET application_name = 'poisoned'"), vec![])
            .await?;
        db.raw_execute(
            AssertSqlSafe("CREATE TEMP TABLE poison_temp (id BIGINT)"),
            vec![],
        )
        .await?;
        // Next checkouts see the pinned schema, reset GUCs, and
        // no temp table; model queries resolve in the schema.
        let rows = db
            .raw_fetch_rows(
                AssertSqlSafe(
                    "SELECT current_setting('search_path') AS sp, \
                     current_setting('application_name') AS app",
                ),
                vec![],
            )
            .await?;
        assert_eq!(
            rows[0].get("sp"),
            Some(&Value::Text(schema.clone())),
            "search_path re-pinned per acquire"
        );
        assert_ne!(
            rows[0].get("app"),
            Some(&Value::Text("poisoned".to_owned())),
            "application_name reset per acquire"
        );
        let temp_count = db
            .raw_fetch_scalar_i64(
                AssertSqlSafe(
                    "SELECT COUNT(*) FROM pg_class \
                     WHERE relname = 'poison_temp' \
                       AND relnamespace = pg_my_temp_schema()",
                ),
                vec![],
            )
            .await?;
        assert_eq!(temp_count, Some(0), "temp table dropped per acquire");
        User::create(&test_db, 2).await?;
        assert_eq!(user_count(&test_db).await, 2);
        // A raw BEGIN left open: the connection is discarded
        // rather than handed out mid-transaction.
        db.raw_execute(AssertSqlSafe("BEGIN"), vec![]).await?;
        assert_eq!(user_count(&test_db).await, 2);
        User::create(&test_db, 3).await?;
        assert_eq!(user_count(&test_db).await, 3);
        Ok::<(), relora_test::Error>(())
    }
    .await;
    test_db.cleanup().await.unwrap();
    result.unwrap();
}

/// M4 regression: truncate has no CASCADE (foreign-key
/// dependents, inside or outside the schema, block it), and
/// cleanup refuses when external objects depend on the schema
/// instead of cascading the drop outside it.
#[tokio::test]
async fn truncate_and_cleanup_refuse_external_dependents() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let ddl: &[&str] = &[
        "CREATE TABLE parents (id BIGINT PRIMARY KEY)",
        "CREATE TABLE children (id BIGINT PRIMARY KEY, \
         parent_id BIGINT NOT NULL REFERENCES parents(id))",
    ];
    let test_db = builder(&url).setup_with_ddl(ddl).await.unwrap();
    let schema = test_db.schema().to_owned();
    let suffix = relora_test::unique_suffix(0);
    let ext_table = format!("relora_ext_fk_{suffix}");
    let ext_view = format!("relora_ext_view_{suffix}");
    let admin = Database::connect(&url).await.unwrap();

    let result = async {
        let db = test_db.database();
        db.raw_execute(AssertSqlSafe("INSERT INTO parents VALUES (1)"), vec![])
            .await?;
        db.raw_execute(AssertSqlSafe("INSERT INTO children VALUES (10, 1)"), vec![])
            .await?;
        // No CASCADE: truncating only the parent is refused and
        // nothing is truncated.
        assert!(test_db.truncate(&["parents"]).await.is_err());
        let parents = db
            .raw_fetch_scalar_i64(AssertSqlSafe("SELECT COUNT(*) FROM parents"), vec![])
            .await?;
        assert_eq!(parents, Some(1));
        // Listing both tables truncates together.
        test_db.truncate(&["parents", "children"]).await?;
        let parents = db
            .raw_fetch_scalar_i64(AssertSqlSafe("SELECT COUNT(*) FROM parents"), vec![])
            .await?;
        assert_eq!(parents, Some(0));

        // External dependents: a public FK table and view.
        db.raw_execute(AssertSqlSafe("INSERT INTO parents VALUES (2)"), vec![])
            .await?;
        let create_ext = format!(
            "CREATE TABLE public.{ext_table} (id BIGINT PRIMARY KEY, \
             parent_id BIGINT NOT NULL REFERENCES \"{schema}\".parents(id))"
        );
        admin
            .raw_execute(AssertSqlSafe(&create_ext), vec![])
            .await?;
        let insert_ext = format!("INSERT INTO public.{ext_table} VALUES (1, 2)");
        admin
            .raw_execute(AssertSqlSafe(&insert_ext), vec![])
            .await?;
        let create_view =
            format!("CREATE VIEW public.{ext_view} AS SELECT * FROM \"{schema}\".parents");
        admin
            .raw_execute(AssertSqlSafe(&create_view), vec![])
            .await?;

        // Truncate cannot cascade into the public table.
        assert!(test_db.truncate(&["parents"]).await.is_err());
        let count_ext = format!("SELECT COUNT(*) FROM public.{ext_table}");
        let ext_rows = admin
            .raw_fetch_scalar_i64(AssertSqlSafe(&count_ext), vec![])
            .await?;
        assert_eq!(ext_rows, Some(1), "external table untouched");
        Ok::<(), relora_test::Error>(())
    }
    .await;
    result.unwrap();

    // Cleanup refuses and leaves schema + external objects alone.
    let err = test_db.cleanup().await.unwrap_err();
    assert!(
        matches!(err, Error::ExternalDependents { schema: ref err_schema, dependents }
            if err_schema == &schema && dependents >= 2),
        "{err:?}"
    );
    let schema_count = admin
        .raw_fetch_scalar_i64(
            AssertSqlSafe("SELECT COUNT(*) FROM pg_namespace WHERE nspname = $1"),
            vec![Value::Text(schema.clone())],
        )
        .await
        .unwrap();
    assert_eq!(schema_count, Some(1), "schema left untouched");
    let count_ext = format!("SELECT COUNT(*) FROM public.{ext_table}");
    assert_eq!(
        admin
            .raw_fetch_scalar_i64(AssertSqlSafe(&count_ext), vec![])
            .await
            .unwrap(),
        Some(1),
        "external table left untouched"
    );

    // Drop the dependents, then the schema can go.
    for drop in [
        format!("DROP VIEW IF EXISTS public.{ext_view}"),
        format!("DROP TABLE IF EXISTS public.{ext_table}"),
        format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
    ] {
        admin
            .raw_execute(AssertSqlSafe(&drop), vec![])
            .await
            .unwrap();
    }
    admin.close().await;
}

/// Runs one raw statement on the admin connection.
async fn admin_exec(admin: &Database, sql: &str) {
    admin.raw_execute(AssertSqlSafe(sql), vec![]).await.unwrap();
}

/// Scalar count query on the admin connection.
async fn admin_count(admin: &Database, sql: &str) -> i64 {
    admin
        .raw_fetch_scalar_i64(AssertSqlSafe(sql), vec![])
        .await
        .unwrap()
        .unwrap()
}

/// M1 regression (audit 3): partition/inheritance trees crossing
/// the schema boundary. Truncating an internal partition/child
/// would delete rows visible through an external parent, and
/// truncating an internal parent would truncate external
/// partitions/children; cleanup dropping the schema would drop
/// the internal side of such a tree (and external partitions of
/// an internal parent). Both must refuse and touch nothing.
/// Internal-only trees truncate and clean up normally.
#[tokio::test]
async fn partition_inheritance_crossing_schema_refused() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let admin = Database::connect(&url).await.unwrap();
    let suffix = relora_test::unique_suffix(0);
    internal_child_of_external_parent(&url, &admin, &suffix).await;
    internal_parent_with_external_child(&url, &admin, &suffix).await;
    internal_tree_truncates_and_cleans_up(&url).await;
    admin.close().await;
}

/// Internal partition/child of external parent/base: truncate
/// and cleanup refuse, external rows untouched.
async fn internal_child_of_external_parent(url: &str, admin: &Database, suffix: &str) {
    let ext_parent = format!("relora_ext_parent_{suffix}");
    let ext_base = format!("relora_ext_base_{suffix}");
    // Internal partition of an external parent + internal
    // inheritance child of an external base.
    let test_db = builder(url).setup().await.unwrap();
    let schema = test_db.schema().to_owned();
    admin_exec(
        admin,
        &format!("CREATE TABLE public.{ext_parent} (id INT) PARTITION BY RANGE (id)"),
    )
    .await;
    admin_exec(
        admin,
        &format!(
            "CREATE TABLE \"{schema}\".part PARTITION OF public.{ext_parent} \
             FOR VALUES FROM (0) TO (100)"
        ),
    )
    .await;
    admin_exec(admin, &format!("CREATE TABLE public.{ext_base} (id INT)")).await;
    admin_exec(
        admin,
        &format!("CREATE TABLE \"{schema}\".child () INHERITS (public.{ext_base})"),
    )
    .await;
    admin_exec(
        admin,
        &format!("INSERT INTO public.{ext_parent} VALUES (1)"),
    )
    .await;
    admin_exec(admin, &format!("INSERT INTO \"{schema}\".child VALUES (2)")).await;

    for table in ["part", "child"] {
        let err = test_db.truncate(&[table]).await.unwrap_err();
        assert!(
            matches!(err, Error::CrossSchemaInheritance { external_relations, .. }
                if external_relations >= 1),
            "{table}: {err:?}"
        );
    }
    assert_eq!(
        admin_count(admin, &format!("SELECT COUNT(*) FROM public.{ext_parent}")).await,
        1,
        "external parent row untouched"
    );
    assert_eq!(
        admin_count(admin, &format!("SELECT COUNT(*) FROM public.{ext_base}")).await,
        1,
        "external base still sees the child row"
    );
    let err = test_db.cleanup().await.unwrap_err();
    assert!(
        matches!(err, Error::ExternalDependents { .. }),
        "cleanup must refuse cross-schema trees: {err:?}"
    );
    assert_eq!(
        admin_count(
            admin,
            &format!("SELECT COUNT(*) FROM pg_namespace WHERE nspname = '{schema}'")
        )
        .await,
        1,
        "schema left untouched"
    );
    for drop in [
        format!("DROP TABLE IF EXISTS \"{schema}\".part"),
        format!("DROP TABLE IF EXISTS \"{schema}\".child"),
        format!("DROP TABLE IF EXISTS public.{ext_parent}"),
        format!("DROP TABLE IF EXISTS public.{ext_base}"),
        format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
    ] {
        admin_exec(admin, &drop).await;
    }
}

/// Internal parent/base with external partition/child: truncate
/// and cleanup refuse, external rows untouched.
async fn internal_parent_with_external_child(url: &str, admin: &Database, suffix: &str) {
    let ext_part = format!("relora_ext_part_{suffix}");
    let ext_child = format!("relora_ext_child_{suffix}");
    // Internal parent with external partition + external
    // inheritance child of an internal base.
    let test_db = builder(url).setup().await.unwrap();
    let schema = test_db.schema().to_owned();
    admin_exec(
        admin,
        &format!("CREATE TABLE \"{schema}\".parent (id INT) PARTITION BY RANGE (id)"),
    )
    .await;
    admin_exec(
        admin,
        &format!(
            "CREATE TABLE public.{ext_part} PARTITION OF \"{schema}\".parent \
             FOR VALUES FROM (0) TO (100)"
        ),
    )
    .await;
    admin_exec(admin, &format!("CREATE TABLE \"{schema}\".base (id INT)")).await;
    admin_exec(
        admin,
        &format!("CREATE TABLE public.{ext_child} () INHERITS (\"{schema}\".base)"),
    )
    .await;
    admin_exec(
        admin,
        &format!("INSERT INTO \"{schema}\".parent VALUES (1)"),
    )
    .await;
    admin_exec(admin, &format!("INSERT INTO public.{ext_child} VALUES (2)")).await;

    for table in ["parent", "base"] {
        let err = test_db.truncate(&[table]).await.unwrap_err();
        assert!(
            matches!(err, Error::CrossSchemaInheritance { .. }),
            "{table}: {err:?}"
        );
    }
    assert_eq!(
        admin_count(admin, &format!("SELECT COUNT(*) FROM public.{ext_part}")).await,
        1,
        "external partition row untouched"
    );
    assert_eq!(
        admin_count(admin, &format!("SELECT COUNT(*) FROM public.{ext_child}")).await,
        1,
        "external child row untouched"
    );
    let err = test_db.cleanup().await.unwrap_err();
    assert!(
        matches!(err, Error::ExternalDependents { .. }),
        "cleanup must refuse: {err:?}"
    );
    for drop in [
        format!("DROP TABLE IF EXISTS public.{ext_part}"),
        format!("DROP TABLE IF EXISTS public.{ext_child}"),
        format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
    ] {
        admin_exec(admin, &drop).await;
    }
}

/// Internal-only trees (plus internal sequence/type/function)
/// truncate and clean up normally.
async fn internal_tree_truncates_and_cleans_up(url: &str) {
    // Internal-only partition/inheritance trees truncate and
    // clean up normally, alongside non-relation objects
    // (sequence, type, function) with only internal references.
    let ddl: &[&str] = &[
        "CREATE TABLE parent (id INT) PARTITION BY RANGE (id)",
        "CREATE TABLE part PARTITION OF parent FOR VALUES FROM (0) TO (100)",
        "CREATE TABLE base (id INT)",
        "CREATE TABLE child () INHERITS (base)",
        "CREATE SEQUENCE seq",
        "CREATE TYPE mood AS ENUM ('a', 'b')",
        "CREATE FUNCTION answer() RETURNS INT LANGUAGE SQL AS 'SELECT 42'",
        "CREATE TABLE uses_all (id BIGINT DEFAULT nextval('seq'), \
         m mood, x INT DEFAULT answer())",
    ];
    let test_db = builder(url).setup_with_ddl(ddl).await.unwrap();
    let db = test_db.database();
    for insert in [
        "INSERT INTO parent VALUES (1)",
        "INSERT INTO child VALUES (2)",
        "INSERT INTO uses_all DEFAULT VALUES",
    ] {
        db.raw_execute(AssertSqlSafe(insert), vec![]).await.unwrap();
    }
    test_db.truncate(&["parent"]).await.unwrap();
    test_db.truncate(&["part", "child"]).await.unwrap();
    assert_eq!(
        db.raw_fetch_scalar_i64(AssertSqlSafe("SELECT COUNT(*) FROM parent"), vec![])
            .await
            .unwrap(),
        Some(0)
    );
    test_db.cleanup().await.unwrap();
}

/// M1 regression (audit 3), non-relation side: existing external
/// references to an internal sequence/type/function are detected
/// by cleanup's `pg_depend` check (they cannot be locked, so
/// this covers the check, not concurrent creation — see the
/// documented caveat on `TestDb::cleanup`).
#[tokio::test]
async fn cleanup_refuses_external_non_relation_dependents() {
    let Some(url) = env_url() else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let admin = Database::connect(&url).await.unwrap();
    let suffix = relora_test::unique_suffix(0);
    let ext_table = format!("relora_ext_nonrel_{suffix}");
    let ddl: &[&str] = &[
        "CREATE SEQUENCE seq",
        "CREATE TYPE mood AS ENUM ('a', 'b')",
        "CREATE FUNCTION answer() RETURNS INT LANGUAGE SQL AS 'SELECT 42'",
    ];
    let test_db = builder(&url).setup_with_ddl(ddl).await.unwrap();
    let schema = test_db.schema().to_owned();
    admin_exec(
        &admin,
        &format!(
            "CREATE TABLE public.{ext_table} (\
             id BIGINT DEFAULT nextval('\"{schema}\".seq'), \
             m \"{schema}\".mood, \
             x INT DEFAULT \"{schema}\".answer())"
        ),
    )
    .await;
    let err = test_db.cleanup().await.unwrap_err();
    assert!(
        matches!(err, Error::ExternalDependents { dependents, .. } if dependents >= 1),
        "{err:?}"
    );
    assert_eq!(
        admin_count(
            &admin,
            &format!("SELECT COUNT(*) FROM pg_namespace WHERE nspname = '{schema}'")
        )
        .await,
        1,
        "schema left untouched"
    );
    admin_exec(&admin, &format!("DROP TABLE IF EXISTS public.{ext_table}")).await;
    admin_exec(
        &admin,
        &format!("DROP SCHEMA IF EXISTS \"{schema}\" CASCADE"),
    )
    .await;
    admin.close().await;
}

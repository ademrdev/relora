//! Integration tests against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL`. Without it the test is a no-op pass
//! (CI provides a database). Compile-time transaction misuse checks
//! live in doctests on the crate root.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora_core::{
    ArrayElementType, AssertSqlSafe, ConstraintKind, Error, Executor, FromValue, IntoValue, Value,
};
use relora_postgres::{Database, DatabaseOptions, IsolationLevel, TxOptions};

fn table_name() -> String {
    format!("relora_phase2_test_{}", std::process::id())
}

/// Asserts a future is `Send` (transactions must cross `.await`
/// points in multi-threaded Tokio tasks).
fn assert_send<T: Send>(future: T) -> T {
    future
}

#[tokio::test]
async fn postgres_executor_transactions_and_errors() {
    let Ok(url) = std::env::var("RELORA_TEST_DATABASE_URL") else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping Postgres integration test");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    let table = table_name();
    let create = format!(
        "CREATE TABLE {table} (\
            id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
            email TEXT NOT NULL UNIQUE, \
            age INTEGER, \
            tags TEXT[] NOT NULL DEFAULT '{{}}', \
            avatar BYTEA, \
            meta JSONB, \
            status TEXT NOT NULL DEFAULT 'active')"
    );
    db.raw_execute(AssertSqlSafe(&create), vec![])
        .await
        .unwrap();

    let result = run_checks(&db, &table).await;

    let drop = format!("DROP TABLE IF EXISTS {table}");
    db.raw_execute(AssertSqlSafe(&drop), vec![]).await.unwrap();
    db.close().await;
    result.unwrap();
}

async fn run_checks(db: &Database, table: &str) -> relora_core::Result<()> {
    // Insert with bound params, NULL age, array, bytes, json.
    let insert = format!(
        "INSERT INTO {table} (email, age, tags, avatar, meta, status) \
         VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"
    );
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe(&insert),
            vec![
                Value::Text("ada@example.com".to_owned()),
                Value::Null,
                Value::array(
                    ArrayElementType::Text,
                    vec![Value::Text("x".to_owned()), Value::Text("y".to_owned())],
                )
                .unwrap(),
                Value::Bytes(vec![9, 8, 7]),
                Value::Json(serde_json::json!({"a": 1})),
                Value::Text("on-hold".to_owned()),
            ],
        )
        .await?;
    let id = rows[0].get("id").cloned().unwrap();
    assert!(matches!(id, Value::I64(_)));

    // Read back through raw rows: types round-trip.
    let select = format!("SELECT email, age, tags, avatar, meta, status FROM {table}");
    let rows = db.raw_fetch_rows(AssertSqlSafe(&select), vec![]).await?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get("age"), Some(&Value::Null));
    assert_eq!(
        rows[0].get("tags"),
        Some(
            &Value::array(
                ArrayElementType::Text,
                vec![Value::Text("x".to_owned()), Value::Text("y".to_owned())],
            )
            .unwrap()
        )
    );
    assert_eq!(rows[0].get("avatar"), Some(&Value::Bytes(vec![9, 8, 7])));
    assert_eq!(
        rows[0].get("meta"),
        Some(&Value::Json(serde_json::json!({"a": 1})))
    );

    // Scalar count.
    let count_sql = format!("SELECT COUNT(*) FROM {table}");
    let count = db
        .raw_fetch_scalar_i64(AssertSqlSafe(&count_sql), vec![])
        .await?;
    assert_eq!(count, Some(1));

    // Unique violation maps to typed constraint error, sanitized.
    let err = db
        .raw_execute(
            AssertSqlSafe(&insert),
            vec![
                Value::Text("ada@example.com".to_owned()),
                Value::I32(1),
                Vec::<String>::new().to_value(),
                Value::Null,
                Value::Null,
                Value::Text("active".to_owned()),
            ],
        )
        .await
        .unwrap_err();
    match &err {
        Error::Constraint(violation) => {
            assert_eq!(violation.kind, ConstraintKind::Unique);
            assert_eq!(violation.sqlstate, "23505");
            assert_eq!(violation.table.as_deref(), Some(table));
        }
        other => panic!("expected constraint error, got {other:?}"),
    }
    assert!(!err.to_string().contains("ada@example.com"));

    typed_array_and_type_checks(db, table).await?;

    let insert_email = format!("INSERT INTO {table} (email) VALUES ($1)");
    tx_checks(db, table, &insert_email, &count_sql).await?;
    Ok(())
}

/// Transaction, savepoint, and read-only checks.
async fn tx_checks(
    db: &Database,
    table: &str,
    insert_email: &str,
    count_sql: &str,
) -> relora_core::Result<()> {
    // Transaction closure: commit path.
    db.transaction(async |tx| {
        tx.raw_execute(
            AssertSqlSafe(insert_email),
            vec![Value::Text("grace@example.com".to_owned())],
        )
        .await?;
        Ok(())
    })
    .await?;

    // Transaction closure: early return via `?` rolls back.
    let failed: relora_core::Result<()> = db
        .transaction(async |tx| {
            tx.raw_execute(
                AssertSqlSafe(insert_email),
                vec![Value::Text("rolled-back@example.com".to_owned())],
            )
            .await?;
            Err(Error::invalid_query("abort on purpose"))
        })
        .await;
    assert!(failed.is_err());

    // Nested savepoints: inner rollback keeps outer work.
    let tx_future = db.transaction(async |tx| {
        tx.raw_execute(
            AssertSqlSafe(insert_email),
            vec![Value::Text("outer@example.com".to_owned())],
        )
        .await?;
        let inner: relora_core::Result<()> = tx
            .savepoint(async |tx| {
                tx.raw_execute(
                    AssertSqlSafe(insert_email),
                    vec![Value::Text("inner-rolled-back@example.com".to_owned())],
                )
                .await?;
                // Nested-nested savepoint that succeeds.
                tx.savepoint(async |tx| {
                    tx.raw_execute(
                        AssertSqlSafe(insert_email),
                        vec![Value::Text("inner-kept@example.com".to_owned())],
                    )
                    .await?;
                    Ok(())
                })
                .await?;
                Err(Error::invalid_query("roll back inner savepoint"))
            })
            .await;
        assert!(inner.is_err());
        // A later savepoint that succeeds persists.
        tx.savepoint(async |tx| {
            tx.raw_execute(
                AssertSqlSafe(insert_email),
                vec![Value::Text("kept@example.com".to_owned())],
            )
            .await?;
            Ok(())
        })
        .await?;
        Ok(())
    });
    assert_send(tx_future).await?;

    let emails_sql = format!("SELECT email FROM {table} ORDER BY email");
    let rows = db
        .raw_fetch_rows(AssertSqlSafe(&emails_sql), vec![])
        .await?;
    let emails: Vec<&Value> = rows.iter().filter_map(|row| row.get("email")).collect();
    assert_eq!(
        emails,
        vec![
            &Value::Text("ada@example.com".to_owned()),
            &Value::Text("grace@example.com".to_owned()),
            &Value::Text("kept@example.com".to_owned()),
            &Value::Text("outer@example.com".to_owned()),
        ],
        "rolled-back rows must be absent; note inner-kept is rolled back with its parent savepoint"
    );

    tx_checks_manual(db, insert_email, count_sql).await
}

/// Read-only and manual begin/commit checks.
async fn tx_checks_manual(
    db: &Database,
    insert_email: &str,
    count_sql: &str,
) -> relora_core::Result<()> {
    // Read-only transaction rejects writes at the database.
    let read_only = db
        .transaction_with(
            TxOptions::default()
                .isolation(IsolationLevel::RepeatableRead)
                .read_only(),
            async |tx| {
                tx.raw_execute(
                    AssertSqlSafe(insert_email),
                    vec![Value::Text("nope@example.com".to_owned())],
                )
                .await
                .map(|_| ())
            },
        )
        .await;
    assert!(read_only.is_err());

    // Manual begin/commit.
    let tx = db.begin().await?;
    tx.raw_execute(
        AssertSqlSafe(insert_email),
        vec![Value::Text("manual@example.com".to_owned())],
    )
    .await?;
    // Executor trait works on &Transaction too.
    let in_tx = tx
        .fetch_scalar_i64(AssertSqlSafe(count_sql).into(), vec![])
        .await?
        .unwrap();
    assert_eq!(in_tx, 5);
    tx.commit().await?;

    Ok(())
}

/// Typed arrays (empty / all-NULL / mismatched), TIMESTAMP and
/// JSON rejection, and lock-timeout mapping.
async fn typed_array_and_type_checks(db: &Database, table: &str) -> relora_core::Result<()> {
    let arrays = format!("{table}_arrays");
    let create = format!(
        "CREATE TABLE {arrays} (ids BIGINT[] NOT NULL, refs UUID[], \
         stamps TIMESTAMPTZ[], docs JSONB[], chunks BYTEA[], blob BYTEA)"
    );
    db.raw_execute(AssertSqlSafe(&create), vec![]).await?;
    let result = typed_array_checks_inner(db, &arrays).await;
    let drop = format!("DROP TABLE IF EXISTS {arrays}");
    db.raw_execute(AssertSqlSafe(&drop), vec![]).await?;
    result
}

/// `Vec<Option<u8>>` (`BYTEA[]`) vs `Vec<u8>` (`BYTEA`) round-trips.
async fn bytea_array_checks(db: &Database, arrays: &str) -> relora_core::Result<()> {
    // Vec<Option<u8>> is BYTEA[] (one-byte elements / NULL);
    // Vec<u8> is a single BYTEA. Both round-trip through PG.
    let insert_bytes = format!(
        "INSERT INTO {arrays} (ids, chunks, blob) VALUES ($1, $2, $3) \
         RETURNING chunks, blob"
    );
    let chunks: Vec<Option<u8>> = vec![Some(1), None, Some(255)];
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe(&insert_bytes),
            vec![
                Vec::<i64>::new().to_value(),
                chunks.to_value(),
                vec![9_u8, 8, 7].to_value(),
            ],
        )
        .await?;
    assert_eq!(
        rows[0].get("chunks"),
        Some(
            &Value::array(
                ArrayElementType::Bytes,
                vec![Value::Bytes(vec![1]), Value::Null, Value::Bytes(vec![255])],
            )
            .unwrap()
        )
    );
    assert_eq!(
        Vec::<Option<u8>>::from_value(rows[0].get("chunks").cloned().unwrap(), "chunks").unwrap(),
        chunks
    );
    assert_eq!(rows[0].get("blob"), Some(&Value::Bytes(vec![9, 8, 7])));
    // Empty and all-NULL BYTEA[] keep their type.
    for empty in [Vec::<Option<u8>>::new(), vec![None, None]] {
        let rows = db
            .raw_fetch_rows(
                AssertSqlSafe(&insert_bytes),
                vec![Vec::<i64>::new().to_value(), empty.to_value(), Value::Null],
            )
            .await?;
        assert_eq!(
            Vec::<Option<u8>>::from_value(rows[0].get("chunks").cloned().unwrap(), "chunks")
                .unwrap(),
            empty
        );
    }

    Ok(())
}

async fn typed_array_checks_inner(db: &Database, arrays: &str) -> relora_core::Result<()> {
    let insert = format!("INSERT INTO {arrays} (ids, refs) VALUES ($1, $2) RETURNING ids, refs");
    // Empty BIGINT[] and all-NULL UUID[] keep type and length.
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe(&insert),
            vec![
                Vec::<i64>::new().to_value(),
                vec![None::<uuid::Uuid>, None].to_value(),
            ],
        )
        .await?;
    assert_eq!(
        rows[0].get("ids"),
        Some(&Value::array(ArrayElementType::I64, vec![]).unwrap())
    );
    assert_eq!(
        rows[0].get("refs"),
        Some(&Value::array(ArrayElementType::Uuid, vec![Value::Null, Value::Null]).unwrap())
    );
    // Non-empty with NULL elements round-trips.
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe(&insert),
            vec![vec![Some(1_i64), None, Some(3)].to_value(), Value::Null],
        )
        .await?;
    assert_eq!(
        rows[0].get("ids"),
        Some(
            &Value::array(
                ArrayElementType::I64,
                vec![Value::I64(1), Value::Null, Value::I64(3)],
            )
            .unwrap()
        )
    );
    bytea_array_checks(db, arrays).await?;

    // Mismatched elements are an Encode error, never bound as NULL.
    let err = db
        .raw_execute(
            AssertSqlSafe(&insert),
            vec![
                Value::Array {
                    element: ArrayElementType::I64,
                    items: vec![Value::Text("nope".to_owned())],
                },
                Value::Null,
            ],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Encode { .. }), "{err:?}");

    // Naive TIMESTAMP and plain JSON are decode errors; the
    // TIMESTAMPTZ / JSONB forms decode fine.
    for (sql, needle) in [
        ("SELECT TIMESTAMP '2026-01-01 00:00:00' AS v", "TIMESTAMPTZ"),
        (
            "SELECT ARRAY[TIMESTAMP '2026-01-01 00:00:00'] AS v",
            "TIMESTAMPTZ",
        ),
        ("SELECT '{\"a\":1}'::JSON AS v", "JSONB"),
        ("SELECT ARRAY['{\"a\":1}'::JSON] AS v", "JSONB"),
        // NULL does not mask an unsupported type.
        ("SELECT NULL::TIMESTAMP AS v", "TIMESTAMPTZ"),
        ("SELECT NULL::TIMESTAMP[] AS v", "TIMESTAMPTZ"),
        ("SELECT NULL::JSON AS v", "JSONB"),
        ("SELECT NULL::JSON[] AS v", "JSONB"),
        ("SELECT NULL::NUMERIC AS v", "NUMERIC"),
    ] {
        let err = db
            .raw_fetch_rows(AssertSqlSafe(sql), vec![])
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Decode { .. }), "{sql}: {err:?}");
        assert!(err.to_string().contains(needle), "{sql}: {err}");
    }
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe(
                "SELECT TIMESTAMPTZ '2026-01-01T00:00:00Z' AS ts, '{\"a\":1}'::JSONB AS doc",
            ),
            vec![],
        )
        .await?;
    assert!(matches!(rows[0].get("ts"), Some(Value::Timestamp(_))));
    assert!(matches!(rows[0].get("doc"), Some(Value::Json(_))));
    // NULL in a supported type is still Value::Null.
    char_family_checks(db).await?;
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe("SELECT NULL::TIMESTAMPTZ AS ts, NULL::JSONB AS doc"),
            vec![],
        )
        .await?;
    assert_eq!(rows[0].get("ts"), Some(&Value::Null));
    assert_eq!(rows[0].get("doc"), Some(&Value::Null));
    Ok(())
}

/// Statement timeout option: a slow statement maps to
/// `Error::QueryTimeout`.
#[tokio::test]
async fn statement_timeout_maps_to_query_timeout() {
    let Ok(url) = std::env::var("RELORA_TEST_DATABASE_URL") else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect_with(
        &url,
        DatabaseOptions {
            statement_timeout: Some(std::time::Duration::from_millis(50)),
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    let err = db
        .raw_execute(AssertSqlSafe("SELECT pg_sleep(2)"), vec![])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::QueryTimeout), "{err:?}");
    db.close().await;

    // A sub-millisecond timeout rounds up to 1ms; it must not
    // become 0, which would disable statement_timeout entirely.
    let db = Database::connect_with(
        &url,
        DatabaseOptions {
            statement_timeout: Some(std::time::Duration::from_micros(500)),
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    let err = db
        .raw_execute(AssertSqlSafe("SELECT pg_sleep(0.05)"), vec![])
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::QueryTimeout),
        "sub-ms timeout must still fire: {err:?}"
    );
    db.close().await;
}

/// BPCHAR[]/NAME[]/`"char"` decode as text.
async fn char_family_checks(db: &Database) -> relora_core::Result<()> {
    // Text-family arrays and the single-byte "char" type decode
    // as text: BPCHAR[] (char(n)[]), NAME[], "char" scalar/array
    // (sqlx decodes CHAR as i8, not String).
    let rows = db
        .raw_fetch_rows(
            AssertSqlSafe(
                "SELECT 'a'::\"char\" AS c, ARRAY['a', NULL, 'b']::\"char\"[] AS cs, \
                 ARRAY['x', 'yy']::CHAR(3)[] AS bs, 'nm'::NAME AS n, \
                 ARRAY['one', NULL]::NAME[] AS ns, NULL::\"char\" AS null_c",
            ),
            vec![],
        )
        .await?;
    assert_eq!(rows[0].get("c"), Some(&Value::Text("a".to_owned())));
    assert_eq!(
        rows[0].get("cs"),
        Some(
            &Value::array(
                ArrayElementType::Text,
                vec![
                    Value::Text("a".to_owned()),
                    Value::Null,
                    Value::Text("b".to_owned())
                ],
            )
            .unwrap()
        )
    );
    // BPCHAR elements keep their blank padding.
    assert_eq!(
        rows[0].get("bs"),
        Some(
            &Value::array(
                ArrayElementType::Text,
                vec![Value::Text("x  ".to_owned()), Value::Text("yy ".to_owned())],
            )
            .unwrap()
        )
    );
    assert_eq!(rows[0].get("n"), Some(&Value::Text("nm".to_owned())));
    assert_eq!(
        rows[0].get("ns"),
        Some(
            &Value::array(
                ArrayElementType::Text,
                vec![Value::Text("one".to_owned()), Value::Null],
            )
            .unwrap()
        )
    );
    assert_eq!(rows[0].get("null_c"), Some(&Value::Null));
    Ok(())
}

//! Index-decode fast path against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it): model
//! fetches and `include` relation loads decode by column
//! index without materializing column names, and must keep
//! the raw-row path's errors exactly — in particular, a NULL
//! in an unsupported column type (naive `TIMESTAMP`) is a
//! decode error, never a silent `None`.
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::core::{AssertSqlSafe, Error};
use relora::jiff::Timestamp;
use relora::{Database, Model as DeriveModel};

/// Author for the include leg.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_o2_authors")]
#[relora(has_many(name = "notes", target = Note, foreign_key = "author_id"))]
pub struct Author {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
}

/// Note whose `noted_at` column is naive `TIMESTAMP` in the
/// database while the model declares a `Timestamp`
/// (`TIMESTAMPTZ`): schema drift the decoder must reject.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_o2_notes")]
#[relora(belongs_to(name = "author", target = Author, foreign_key = "author_id"))]
pub struct Note {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Author foreign key.
    pub author_id: i64,
    /// Declared `TIMESTAMPTZ`, stored naive.
    pub noted_at: Option<Timestamp>,
}

const SCHEMA: &[&str] = &[
    "DROP TABLE IF EXISTS relora_o2_notes",
    "DROP TABLE IF EXISTS relora_o2_authors",
    "CREATE TABLE relora_o2_authors (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY)",
    "CREATE TABLE relora_o2_notes (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, author_id BIGINT NOT NULL REFERENCES relora_o2_authors(id), noted_at TIMESTAMP)",
    "INSERT INTO relora_o2_authors DEFAULT VALUES",
    // NULL in the unsupported column: type validation runs
    // before the NULL check, so this row must still error.
    "INSERT INTO relora_o2_notes (author_id, noted_at) VALUES (1, NULL)",
];

const TEARDOWN: &[&str] = &[
    "DROP TABLE IF EXISTS relora_o2_notes",
    "DROP TABLE IF EXISTS relora_o2_authors",
];

#[tokio::test]
async fn unsupported_type_null_errors_through_model_and_include_fetches() {
    let Ok(url) = std::env::var("RELORA_TEST_DATABASE_URL") else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    for statement in SCHEMA {
        db.raw_execute(AssertSqlSafe(statement), vec![])
            .await
            .unwrap();
    }
    let result = run(&db).await;
    for statement in TEARDOWN {
        db.raw_execute(AssertSqlSafe(statement), vec![])
            .await
            .unwrap();
    }
    db.close().await;
    result.unwrap();
}

async fn run(db: &Database) -> relora::Result<()> {
    // Plain model fetch (index decode).
    let err = Note::query().fetch_all(db).await.unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert!(err.to_string().contains("TIMESTAMPTZ"), "{err}");
    assert!(err.to_string().contains("noted_at"), "{err}");
    // Include relation load (index decode through the erased
    // executor) errors identically instead of grouping a
    // silently-nulled row.
    let err = Author::query()
        .include(Author::NOTES)
        .fetch_all(db)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert!(err.to_string().contains("TIMESTAMPTZ"), "{err}");
    // Raw rows keep column names and the same error.
    let err = db
        .raw_fetch_rows(
            AssertSqlSafe("SELECT id, author_id, noted_at FROM relora_o2_notes"),
            vec![],
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    Ok(())
}

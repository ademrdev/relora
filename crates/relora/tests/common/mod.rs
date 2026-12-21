//! Shared models and a capturing stub executor for Phase 2 tests.
//!
//! The stub exists only to verify generated SQL/parameters in unit
//! tests; behavior against a real database is covered by the
//! `postgres_*` integration tests (Relora ships no mock database
//! for user tests).
#![allow(dead_code)]

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;

use relora::Model as DeriveModel;
use relora::core::{Executor, Model, RawRow, Sql, Value};
use relora::jiff::Timestamp;

/// Soft-deletable, versioned user used across Phase 2 tests.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p2_users")]
pub struct User {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Unique among live rows (partial index in test schema).
    #[relora(unique)]
    pub email: String,
    /// Nullable nickname.
    pub nickname: Option<String>,
    /// Age with a database default.
    #[relora(default)]
    pub age: i32,
    /// Creation timestamp.
    #[relora(created_at)]
    pub created_at: Timestamp,
    /// Update timestamp.
    #[relora(updated_at)]
    pub updated_at: Timestamp,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
    /// Optimistic-lock version.
    #[relora(version)]
    pub version: i64,
}

/// Plain model: no soft-delete, timestamps, or version.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p2_tags")]
pub struct Tag {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Unique label.
    #[relora(unique)]
    pub label: String,
}

/// A canned user row.
pub fn sample_user(id: i64, email: &str, age: i32) -> User {
    User {
        id,
        email: email.to_owned(),
        nickname: Some("nick".to_owned()),
        age,
        created_at: Timestamp::from_second(1_700_000_000).unwrap(),
        updated_at: Timestamp::from_second(1_700_000_100).unwrap(),
        deleted_at: None,
        version: 3,
    }
}

/// A `NewUser` with the age default omitted.
pub fn new_user(email: &str) -> NewUser {
    NewUser {
        email: email.to_owned(),
        nickname: None,
        age: None,
    }
}

/// Schema for the Postgres integration tests. The unique index is
/// partial (`WHERE deleted_at IS NULL`), as upsert requires.
#[cfg(feature = "postgres")]
pub const USER_SCHEMA: &[&str] = &[
    "DROP TABLE IF EXISTS relora_p2_users",
    "CREATE TABLE relora_p2_users (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        email TEXT NOT NULL, \
        nickname TEXT, \
        age INTEGER NOT NULL DEFAULT 18, \
        created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
        updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(), \
        deleted_at TIMESTAMPTZ, \
        version BIGINT NOT NULL DEFAULT 1)",
    "CREATE UNIQUE INDEX relora_p2_users_email_live \
        ON relora_p2_users (email) WHERE deleted_at IS NULL",
];

/// Capturing stub executor with queued canned responses.
#[derive(Default)]
pub struct Stub {
    /// Every `(sql, params)` call, in order.
    pub calls: Mutex<Vec<(String, Vec<Value>)>>,
    /// Queued `fetch_models` results (rows as value lists).
    pub model_rows: Mutex<VecDeque<Vec<Vec<Value>>>>,
    /// Queued `fetch_scalar_i64` results.
    pub scalars: Mutex<VecDeque<Option<i64>>>,
    /// Queued `fetch_rows` results (raw value rows).
    pub raw_rows: Mutex<VecDeque<Vec<RawRow>>>,
    /// Rows affected reported by `execute`.
    pub affected: u64,
}

impl Stub {
    /// Stub returning `users` from the first model fetch.
    pub fn with_users(users: &[User]) -> Self {
        let stub = Self::default();
        stub.queue_users(users);
        stub
    }

    /// Queues one `fetch_models` result.
    pub fn queue_users(&self, users: &[User]) {
        self.model_rows
            .lock()
            .unwrap()
            .push_back(users.iter().map(Model::values).collect());
    }

    /// Queues one `fetch_models` result as raw value rows (for
    /// models other than `User`).
    pub fn queue_rows(&self, rows: Vec<Vec<Value>>) {
        self.model_rows.lock().unwrap().push_back(rows);
    }

    /// Queues one `fetch_rows` result as raw value rows
    /// (aggregate terminals).
    pub fn queue_raw_rows(&self, rows: Vec<Vec<Value>>) {
        self.raw_rows.lock().unwrap().push_back(
            rows.into_iter()
                .map(|values| {
                    RawRow::new(
                        values
                            .into_iter()
                            .enumerate()
                            .map(|(i, value)| (format!("c{i}"), value))
                            .collect(),
                    )
                })
                .collect(),
        );
    }

    /// Queues one scalar result.
    pub fn queue_scalar(&self, value: Option<i64>) {
        self.scalars.lock().unwrap().push_back(value);
    }

    /// The `index`-th captured call.
    pub fn call(&self, index: usize) -> (String, Vec<Value>) {
        self.calls.lock().unwrap()[index].clone()
    }

    /// Number of captured calls.
    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }
}

impl Executor for Stub {
    fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<M>>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        let rows = self
            .model_rows
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default();
        std::future::ready(rows.into_iter().map(M::from_values).collect())
    }

    fn execute<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<u64>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        std::future::ready(Ok(self.affected))
    }

    fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Option<i64>>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        let value = self.scalars.lock().unwrap().pop_front().unwrap_or(None);
        std::future::ready(Ok(value))
    }

    fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<RawRow>>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        let rows = self.raw_rows.lock().unwrap().pop_front();
        // `insert_many` reads RETURNING rows through
        // `fetch_rows` (atomic batch hook); serve queued model
        // rows positionally when no raw rows were queued.
        let rows = rows.unwrap_or_else(|| {
            self.model_rows
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_default()
                .into_iter()
                .map(|values| {
                    RawRow::new(
                        values
                            .into_iter()
                            .enumerate()
                            .map(|(i, value)| (format!("c{i}"), value))
                            .collect(),
                    )
                })
                .collect()
        });
        std::future::ready(Ok(rows))
    }
}

/// Connects to the test Postgres and recreates the users table.
/// Returns `None` (skip) when `RELORA_TEST_DATABASE_URL` is unset.
#[cfg(feature = "postgres")]
pub async fn pg_setup() -> Option<relora::Database> {
    let url = std::env::var("RELORA_TEST_DATABASE_URL").ok()?;
    let db = relora::Database::connect(&url).await.unwrap();
    for statement in USER_SCHEMA {
        db.raw_execute(relora::core::AssertSqlSafe(statement), vec![])
            .await
            .unwrap();
    }
    Some(db)
}

/// Drops the test table and closes the pool.
#[cfg(feature = "postgres")]
pub async fn pg_teardown(db: relora::Database) {
    db.raw_execute(
        relora::core::AssertSqlSafe("DROP TABLE IF EXISTS relora_p2_users"),
        vec![],
    )
    .await
    .unwrap();
    db.close().await;
}

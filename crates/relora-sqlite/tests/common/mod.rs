//! Shared models and schema for SQLite parity tests: the same
//! shapes the Postgres integration tests use, with SQLite DDL
//! (storage-class types, partial unique index, text timestamps).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![allow(dead_code)]

use relora_core::AssertSqlSafe;
use relora_core::jiff::Timestamp;
use relora_macros::Model;
use relora_sqlite::Database;

/// Soft-deletable, versioned user (mirrors the Postgres tests).
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "users", crate = "relora_core")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct User {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Unique among live rows (partial index below).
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

/// Post belonging to a user, with comments.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "posts", crate = "relora_core")]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
#[relora(has_many(name = "comments", target = Comment, foreign_key = "post_id"))]
pub struct Post {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Author foreign key.
    pub author_id: i64,
    /// Title.
    pub title: String,
    /// Published flag (bool storage).
    pub published: bool,
}

/// Comment on a post.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "comments", crate = "relora_core")]
#[relora(belongs_to(name = "post", target = Post, foreign_key = "post_id"))]
pub struct Comment {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Post foreign key.
    pub post_id: i64,
    /// Body text.
    pub body: String,
}

/// Every scalar type, for storage-mapping round trips.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "scalars", crate = "relora_core")]
pub struct Scalar {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Bool.
    pub flag: bool,
    /// i16.
    pub small: i16,
    /// i32.
    pub medium: i32,
    /// i64.
    pub big: i64,
    /// f32.
    pub ratio32: f32,
    /// f64.
    pub ratio64: f64,
    /// Text.
    pub name: String,
    /// Bytes.
    pub data: Vec<u8>,
    /// Uuid.
    pub external_id: uuid::Uuid,
    /// Timestamp.
    pub happened_at: Timestamp,
    /// Date.
    pub day: relora_core::jiff::civil::Date,
    /// Time.
    pub at: relora_core::jiff::civil::Time,
    /// JSON.
    pub payload: serde_json::Value,
    /// Nullable text.
    pub note: Option<String>,
}

const SCHEMA: &[&str] = &[
    "CREATE TABLE users (\
        id INTEGER PRIMARY KEY, \
        email TEXT NOT NULL, \
        nickname TEXT, \
        age INTEGER NOT NULL DEFAULT 18, \
        created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), \
        updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), \
        deleted_at TEXT, \
        version INTEGER NOT NULL DEFAULT 1)",
    "CREATE UNIQUE INDEX users_email_live ON users (email) WHERE deleted_at IS NULL",
    "CREATE TABLE posts (\
        id INTEGER PRIMARY KEY, \
        author_id INTEGER NOT NULL REFERENCES users(id), \
        title TEXT NOT NULL, \
        published INTEGER NOT NULL DEFAULT 0 CHECK (published IN (0,1)))",
    "CREATE TABLE comments (\
        id INTEGER PRIMARY KEY, \
        post_id INTEGER NOT NULL REFERENCES posts(id), \
        body TEXT NOT NULL)",
    "CREATE TABLE scalars (\
        id INTEGER PRIMARY KEY, \
        flag INTEGER NOT NULL CHECK (flag IN (0,1)), \
        small INTEGER NOT NULL, \
        medium INTEGER NOT NULL, \
        big INTEGER NOT NULL, \
        ratio32 REAL NOT NULL, \
        ratio64 REAL NOT NULL, \
        name TEXT NOT NULL, \
        data BLOB NOT NULL, \
        external_id TEXT NOT NULL, \
        happened_at TEXT NOT NULL, \
        day TEXT NOT NULL, \
        at TEXT NOT NULL, \
        payload TEXT NOT NULL, \
        note TEXT)",
];

/// Fresh in-memory database with the parity schema applied.
pub async fn setup() -> Database {
    let db = Database::in_memory().await.unwrap();
    for statement in SCHEMA {
        db.raw_execute(AssertSqlSafe(statement), vec![])
            .await
            .unwrap();
    }
    db
}

/// A `NewUser` with the age default omitted.
pub fn new_user(email: &str) -> NewUser {
    NewUser {
        email: email.to_owned(),
        nickname: None,
        age: None,
    }
}

/// A `NewUser` with nickname and age set.
pub fn new_user_full(email: &str, nickname: &str, age: i32) -> NewUser {
    NewUser {
        email: email.to_owned(),
        nickname: Some(nickname.to_owned()),
        age: Some(age),
    }
}

//! Runnable SQLite quickstart: no server needed.
//!
//! Run with:
//! `cargo run -p relora --features sqlite --example sqlite_quickstart`
//!
//! The tables are created inline with raw DDL for demo purposes only,
//! so the example runs with no setup. Real projects create tables
//! with paired migration files (see `docs/guides/migrations.md`),
//! never inline `CREATE TABLE`.

use relora::{AssertSqlSafe, Model};

/// A user row.
#[derive(Model, Debug)]
#[relora(table = "users")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct User {
    /// Generated primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Unique email.
    #[relora(unique)]
    pub email: String,
    /// Age in years.
    pub age: i32,
}

/// A post row.
#[derive(Model, Debug)]
#[relora(table = "posts")]
pub struct Post {
    /// Generated primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Author foreign key.
    pub author_id: i64,
    /// Post title.
    pub title: String,
}

#[tokio::main]
async fn main() -> relora::Result<()> {
    let db = relora::sqlite::Database::in_memory().await?;
    // Demo-only DDL so this example runs standalone; real projects
    // use paired migrations, never inline CREATE TABLE.
    db.raw_execute(
        AssertSqlSafe(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, \
             email TEXT NOT NULL UNIQUE, age INTEGER NOT NULL)",
        ),
        vec![],
    )
    .await?;
    db.raw_execute(
        AssertSqlSafe(
            "CREATE TABLE posts (id INTEGER PRIMARY KEY, \
             author_id INTEGER NOT NULL, title TEXT NOT NULL)",
        ),
        vec![],
    )
    .await?;

    // Active Record insert via the generated `NewUser`.
    let ada = User::insert(
        &db,
        NewUser {
            email: "ada@example.com".to_owned(),
            age: 36,
        },
    )
    .await?;
    Post::insert(
        &db,
        NewPost {
            author_id: ada.id,
            title: "Notes on the Analytical Engine".to_owned(),
        },
    )
    .await?;

    // Typed builder + batched eager loading (no N+1).
    let adults = User::query()
        .filter(User::AGE.ge(18))
        .order_by(User::EMAIL.asc())
        .include(User::POSTS)
        .fetch_all(&db)
        .await?;
    for user in &adults {
        println!("{} has {} post(s)", user.email, user.posts().len());
    }
    Ok(())
}

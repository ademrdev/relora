//! Phase 4.3 joins against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it; CI
//! provides a database): inner/left relation joins,
//! explicit `eq_column` joins, filters on both sides,
//! match filters vs `WHERE` filters, soft-delete matching
//! on both sides (a trashed right row yields `None` on a
//! left join, never elimination of the left row), ordering
//! /limit/offset, count/exists, self-join, and joins inside
//! a transaction.
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::core::AssertSqlSafe;
use relora::jiff::Timestamp;
use relora::{Database, Error, Model};

mod checks;

use checks::*;

/// Soft-deletable author with posts.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "relora_p4_join_authors")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct Author {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Email.
    pub email: String,
    /// Organization (second explicit-join equality).
    pub org_id: i64,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
}

/// Soft-deletable post belonging to an author.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "relora_p4_join_posts")]
#[relora(belongs_to(name = "author", target = Author, foreign_key = "author_id"))]
pub struct Post {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Author foreign key (no FK constraint: orphan rows
    /// exercise the left join from the post side).
    pub author_id: i64,
    /// Organization.
    pub org_id: i64,
    /// Title.
    pub title: String,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
}

/// Self-referential employee for self-joins.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "relora_p4_join_employees")]
#[relora(belongs_to(name = "manager", target = Employee, foreign_key = "manager_id"))]
pub struct Employee {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Manager foreign key (nullable).
    pub manager_id: Option<i64>,
    /// Name.
    pub name: String,
}

const SCHEMA: &[&str] = &[
    "DROP TABLE IF EXISTS relora_p4_join_posts",
    "DROP TABLE IF EXISTS relora_p4_join_authors",
    "DROP TABLE IF EXISTS relora_p4_join_employees",
    "CREATE TABLE relora_p4_join_authors (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        email TEXT NOT NULL, \
        org_id BIGINT NOT NULL, \
        deleted_at TIMESTAMPTZ)",
    "CREATE TABLE relora_p4_join_posts (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        author_id BIGINT NOT NULL, \
        org_id BIGINT NOT NULL, \
        title TEXT NOT NULL, \
        deleted_at TIMESTAMPTZ)",
    "CREATE TABLE relora_p4_join_employees (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        manager_id BIGINT, \
        name TEXT NOT NULL)",
];

const TEARDOWN: &[&str] = &[
    "DROP TABLE IF EXISTS relora_p4_join_posts",
    "DROP TABLE IF EXISTS relora_p4_join_authors",
    "DROP TABLE IF EXISTS relora_p4_join_employees",
];

/// Seeded ids the checks assert against.
struct Seed {
    ada: i64,
    grace: i64,
    linus: i64,
    rust_post: i64,
    cooking_post: i64,
    trashed_rust_post: i64,
    wrong_org_post: i64,
    orphan_post: i64,
    trashed_author_post: i64,
}

#[tokio::test]
async fn joins_postgres() {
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

async fn insert_author(db: &Database, email: &str) -> relora::Result<Author> {
    Author::insert(
        db,
        NewAuthor {
            email: email.to_owned(),
            org_id: 1,
        },
    )
    .await
}

async fn insert_post(
    db: &Database,
    author_id: i64,
    org_id: i64,
    title: &str,
) -> relora::Result<Post> {
    Post::insert(
        db,
        NewPost {
            author_id,
            org_id,
            title: title.to_owned(),
        },
    )
    .await
}

async fn seed(db: &Database) -> relora::Result<Seed> {
    let ada = insert_author(db, "ada@example.com").await?;
    let grace = insert_author(db, "grace@example.com").await?;
    let trashed_author = insert_author(db, "trashed@example.com").await?;
    let linus = insert_author(db, "linus@example.com").await?;

    let rust_post = insert_post(db, ada.id, 1, "rust tips").await?;
    let cooking_post = insert_post(db, ada.id, 1, "cooking").await?;
    let trashed_rust_post = insert_post(db, ada.id, 1, "rust trashed").await?;
    // Same author, different org: relation join includes it,
    // the two-equality explicit join does not.
    let wrong_org_post = insert_post(db, ada.id, 2, "other org").await?;
    let trashed_author_post = insert_post(db, trashed_author.id, 1, "ghost").await?;
    let linus_trashed_post = insert_post(db, linus.id, 1, "rust linus").await?;
    let orphan_post = insert_post(db, 999_999, 1, "orphan").await?;

    // Trash: one of Ada's posts, Linus's only post, and the
    // ghost author (whose post stays live).
    for post_id in [trashed_rust_post.id, linus_trashed_post.id] {
        assert_eq!(
            Post::query()
                .filter(Post::ID.eq(post_id))
                .delete(db)
                .await?,
            1
        );
    }
    assert_eq!(
        Author::query()
            .filter(Author::ID.eq(trashed_author.id))
            .delete(db)
            .await?,
        1
    );

    Ok(Seed {
        ada: ada.id,
        grace: grace.id,
        linus: linus.id,
        rust_post: rust_post.id,
        cooking_post: cooking_post.id,
        trashed_rust_post: trashed_rust_post.id,
        wrong_org_post: wrong_org_post.id,
        orphan_post: orphan_post.id,
        trashed_author_post: trashed_author_post.id,
    })
}

async fn run(db: &Database) -> relora::Result<()> {
    let seed = seed(db).await?;
    inner_left_checks(db, &seed).await?;
    scope_and_belongs_to_checks(db, &seed).await?;
    filter_semantics_checks(db, &seed).await?;
    explicit_and_self_join_checks(db, &seed).await?;
    terminal_checks(db, &seed).await
}

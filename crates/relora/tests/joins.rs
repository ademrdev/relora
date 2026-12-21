//! Typed joins through the derive-generated relation
//! descriptors and column constants, against the capturing
//! stub executor: SQL shapes, soft-delete matching, bound
//! parameters, and pair decode. Real Postgres behavior is in
//! `postgres_joins.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::Stub;
use relora::Model;
use relora::core::Value;
use relora::jiff::Timestamp;

/// Soft-deletable author with posts.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "relora_p4_join_authors")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct Author {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Email (same-named column on both sides is `id` /
    /// `deleted_at`; this one is left-only).
    pub email: String,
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
    /// Author foreign key.
    pub author_id: i64,
    /// Title (right-only column).
    pub title: String,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
}

/// Self-referential model for self-joins.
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

fn author_values(id: i64) -> Vec<Value> {
    vec![
        Value::I64(id),
        Value::Text(format!("author{id}@example.com")),
        Value::Null,
    ]
}

fn post_values(id: i64, author_id: i64) -> Vec<Value> {
    vec![
        Value::I64(id),
        Value::I64(author_id),
        Value::Text(format!("post {id}")),
        Value::Null,
    ]
}

#[test]
fn join_sql_through_derive_descriptors() {
    let sql = Author::query()
        .filter(Author::EMAIL.eq("ada-secret@example.com".to_owned()))
        .left_join(Author::POSTS)
        .match_filter_right(Post::TITLE.contains("rust-secret"))
        .order_by_left(Author::EMAIL.asc())
        .order_by_right(Post::TITLE.asc())
        .limit(10)
        .to_sql()
        .unwrap();
    assert_eq!(
        sql,
        "SELECT \"t0\".\"id\" AS \"t0_id\", \"t0\".\"email\" AS \"t0_email\", \
         \"t0\".\"deleted_at\" AS \"t0_deleted_at\", \
         \"t1\".\"id\" AS \"t1_id\", \"t1\".\"author_id\" AS \"t1_author_id\", \
         \"t1\".\"title\" AS \"t1_title\", \"t1\".\"deleted_at\" AS \"t1_deleted_at\", \
         (\"t0\".\"id\" = \"t1\".\"author_id\") AS \"t1_present\" \
         FROM \"relora_p4_join_authors\" AS \"t0\" \
         LEFT JOIN \"relora_p4_join_posts\" AS \"t1\" \
         ON \"t0\".\"id\" = \"t1\".\"author_id\" \
         AND \"t1\".\"title\" LIKE $1 ESCAPE '\\' \
         AND \"t1\".\"deleted_at\" IS NULL \
         WHERE \"t0\".\"email\" = $2 AND \"t0\".\"deleted_at\" IS NULL \
         ORDER BY \"t0\".\"email\" ASC, \"t1\".\"title\" ASC LIMIT $3"
    );
    assert!(!sql.contains("ada-secret"), "value leaked: {sql}");
    assert!(!sql.contains("rust-secret"), "value leaked: {sql}");

    // belongs_to direction and explicit equality agree.
    let relation_sql = Post::query().inner_join(Post::AUTHOR).to_sql().unwrap();
    let explicit_sql = Post::query()
        .inner_join_on(Post::AUTHOR_ID.eq_column(Author::ID))
        .to_sql()
        .unwrap();
    assert_eq!(relation_sql, explicit_sql);
    assert!(relation_sql.contains("INNER JOIN"), "{relation_sql}");

    // Self-join through the manager relation: same table,
    // aliased sides, no soft-delete columns involved.
    let sql = Employee::query()
        .left_join(Employee::MANAGER)
        .to_sql()
        .unwrap();
    assert!(
        sql.contains(
            "FROM \"relora_p4_join_employees\" AS \"t0\" \
             LEFT JOIN \"relora_p4_join_employees\" AS \"t1\" \
             ON \"t0\".\"manager_id\" = \"t1\".\"id\""
        ),
        "{sql}"
    );
    assert!(!sql.contains("WHERE"), "{sql}");
}

#[tokio::test]
async fn join_terminals_decode_stub_rows() {
    let stub = Stub::default();
    // Matched pair + unmatched author (right all NULL).
    let mut matched = author_values(1);
    matched.extend(post_values(10, 1));
    matched.push(Value::Bool(true)); // t1_present marker
    let mut unmatched = author_values(2);
    unmatched.extend(vec![Value::Null; 5]); // right columns + marker
    stub.queue_raw_rows(vec![matched, unmatched]);
    let pairs = Author::query()
        .left_join(Author::POSTS)
        .order_by_left(Author::ID.asc())
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].0.email, "author1@example.com");
    assert_eq!(
        pairs[0].1.as_ref().map(|post| post.title.as_str()),
        Some("post 10")
    );
    assert_eq!(pairs[1].1, None);
    let (sql, params) = stub.call(0);
    assert!(sql.contains("LEFT JOIN"), "{sql}");
    assert!(params.is_empty(), "{params:?}");

    // Inner fetch_one + count + exists through the stub.
    let mut matched = author_values(1);
    matched.extend(post_values(10, 1));
    matched.push(Value::Bool(true)); // t1_present marker
    stub.queue_raw_rows(vec![matched]);
    let pair = Author::query()
        .inner_join(Author::POSTS)
        .fetch_one(&stub)
        .await
        .unwrap();
    assert_eq!(pair.1.id, 10);

    stub.queue_scalar(Some(4));
    let count = Author::query()
        .left_join(Author::POSTS)
        .count(&stub)
        .await
        .unwrap();
    assert_eq!(count, 4);
    let (sql, _) = stub.call(2);
    assert!(sql.starts_with("SELECT COUNT(*) FROM"), "{sql}");

    stub.queue_scalar(None);
    let exists = Author::query()
        .inner_join(Author::POSTS)
        .filter_right(Post::TITLE.eq("nope".to_owned()))
        .exists(&stub)
        .await
        .unwrap();
    assert!(!exists);
    let (sql, params) = stub.call(3);
    assert!(
        sql.contains("WHERE \"t0\".\"deleted_at\" IS NULL AND \"t1\".\"title\" = $1"),
        "{sql}"
    );
    assert_eq!(params, vec![Value::Text("nope".to_owned()), Value::I64(1)]);
}

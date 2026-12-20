//! `include` eager loading (including nested includes) + lazy
//! relations against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it): batched
//! query counts (no N+1 at any level), soft-delete exclusion
//! at every level, null foreign keys, `has_one` multiplicity,
//! empty-parent/empty-intermediate no-query behavior, and
//! self-relation nesting.
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};

use relora::core::{AssertSqlSafe, Error, Executor, Model, RawRow, Sql, Value};
use relora::jiff::Timestamp;
use relora::{Database, Model as DeriveModel};

/// Author.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3_users")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
#[relora(has_one(target = Profile, foreign_key = "user_id"))]
pub struct User {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Email.
    pub email: String,
}

/// Soft-deletable post.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3_posts")]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
#[relora(belongs_to(name = "editor", target = User, foreign_key = "editor_id"))]
#[relora(has_many(name = "comments", target = Comment, foreign_key = "post_id"))]
pub struct Post {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Author foreign key.
    pub author_id: i64,
    /// Editor foreign key (nullable).
    pub editor_id: Option<i64>,
    /// Title.
    pub title: String,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
}

/// Soft-deletable comment.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3_comments")]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
pub struct Comment {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Post foreign key.
    pub post_id: i64,
    /// Author foreign key.
    pub author_id: i64,
    /// Body.
    pub body: String,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
}

/// Self-relation for nested self-includes.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3_employees")]
#[relora(belongs_to(name = "manager", target = Self, foreign_key = "manager_id"))]
#[relora(has_many(name = "reports", target = Self, foreign_key = "manager_id"))]
pub struct Employee {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Manager foreign key.
    pub manager_id: Option<i64>,
}

/// Profile without a unique constraint on `user_id`, so the
/// `has_one` multiplicity error is reachable.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3_profiles")]
pub struct Profile {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Owner foreign key.
    pub user_id: i64,
}

const SCHEMA: &[&str] = &[
    "DROP TABLE IF EXISTS relora_p3_comments",
    "DROP TABLE IF EXISTS relora_p3_employees",
    "DROP TABLE IF EXISTS relora_p3_profiles",
    "DROP TABLE IF EXISTS relora_p3_posts",
    "DROP TABLE IF EXISTS relora_p3_users",
    "CREATE TABLE relora_p3_users ( id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, email TEXT NOT NULL)",
    "CREATE TABLE relora_p3_posts ( id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, author_id BIGINT NOT NULL REFERENCES relora_p3_users(id), editor_id BIGINT REFERENCES relora_p3_users(id), title TEXT NOT NULL, deleted_at TIMESTAMPTZ)",
    "CREATE TABLE relora_p3_profiles ( id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, user_id BIGINT NOT NULL REFERENCES relora_p3_users(id))",
    "CREATE TABLE relora_p3_comments ( id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, post_id BIGINT NOT NULL REFERENCES relora_p3_posts(id), author_id BIGINT NOT NULL REFERENCES relora_p3_users(id), body TEXT NOT NULL, deleted_at TIMESTAMPTZ)",
    "CREATE TABLE relora_p3_employees ( id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, manager_id BIGINT REFERENCES relora_p3_employees(id))",
];

const TEARDOWN: &[&str] = &[
    "DROP TABLE IF EXISTS relora_p3_comments",
    "DROP TABLE IF EXISTS relora_p3_employees",
    "DROP TABLE IF EXISTS relora_p3_profiles",
    "DROP TABLE IF EXISTS relora_p3_posts",
    "DROP TABLE IF EXISTS relora_p3_users",
];

/// `Executor` wrapper counting statements (query-count/N+1
/// assertions without a relora-test dev-dependency cycle).
struct Counting<'a> {
    inner: &'a Database,
    count: AtomicUsize,
}

impl Counting<'_> {
    fn reset(&self) {
        self.count.store(0, Ordering::SeqCst);
    }

    fn count(&self) -> usize {
        self.count.load(Ordering::SeqCst)
    }
}

impl Executor for Counting<'_> {
    fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<M>>> + Send + 'a {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.inner.fetch_models(sql, params)
    }

    fn execute<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<u64>> + Send + 'a {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.inner.execute(sql, params)
    }

    fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Option<i64>>> + Send + 'a {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.inner.fetch_scalar_i64(sql, params)
    }

    fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<RawRow>>> + Send + 'a {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.inner.fetch_rows(sql, params)
    }
}

#[tokio::test]
async fn include_and_lazy_against_postgres() {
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
    let ada = User::insert(
        db,
        NewUser {
            email: "ada@x.io".to_owned(),
        },
    )
    .await?;
    let grace = User::insert(
        db,
        NewUser {
            email: "grace@x.io".to_owned(),
        },
    )
    .await?;
    let linus = User::insert(
        db,
        NewUser {
            email: "linus@x.io".to_owned(),
        },
    )
    .await?;

    let p1 = Post::insert(
        db,
        NewPost {
            author_id: ada.id,
            editor_id: Some(grace.id),
            title: "one".to_owned(),
        },
    )
    .await?;
    let p2 = Post::insert(
        db,
        NewPost {
            author_id: ada.id,
            editor_id: None,
            title: "two".to_owned(),
        },
    )
    .await?;
    let trashed = Post::insert(
        db,
        NewPost {
            author_id: ada.id,
            editor_id: None,
            title: "trashed".to_owned(),
        },
    )
    .await?;
    Post::delete_by_id(db, trashed.id).await?;
    Profile::insert(db, NewProfile { user_id: grace.id }).await?;

    let counting = Counting {
        inner: db,
        count: AtomicUsize::new(0),
    };

    check_plain(&counting, &grace, &linus, &p1, &p2).await?;
    check_nested(db, &counting, &ada, &grace, &linus, &p1, &p2).await?;
    check_lazy_and_multiplicity(db, &counting, &ada, &grace, &p1, &p2).await
}

async fn check_plain(
    counting: &Counting<'_>,
    grace: &User,
    linus: &User,
    p1: &Post,
    p2: &Post,
) -> relora::Result<()> {
    // Eager: 1 parent query + 1 per relation, for 3 parents.
    let users = User::query()
        .include(User::POSTS)
        .include(User::PROFILE)
        .order_by(User::ID.asc())
        .fetch_all(counting)
        .await?;
    assert_eq!(counting.count(), 3, "batched: parents + posts + profiles");
    assert_eq!(users.len(), 3);
    // Soft-deleted post excluded; primary-key order.
    let ada_titles: Vec<&str> = users[0].posts().iter().map(|p| p.title.as_str()).collect();
    assert_eq!(ada_titles, vec!["one", "two"]);
    assert!(users[0].profile().is_none());
    assert!(users[1].posts().is_empty());
    assert_eq!(users[1].profile().map(|p| p.user_id), Some(grace.id));
    assert!(users[2].posts().is_empty() && users[2].profile().is_none());
    assert_eq!(users[2].id, linus.id);

    // Empty parent set: no relation query.
    counting.reset();
    let none = User::query()
        .filter(User::EMAIL.eq("nobody@x.io".to_owned()))
        .include(User::POSTS)
        .fetch_all(counting)
        .await?;
    assert!(none.is_empty());
    assert_eq!(counting.count(), 1, "only the parent query");

    // belongs_to both ways, null editor.
    counting.reset();
    let posts = Post::query()
        .include(Post::AUTHOR)
        .include(Post::EDITOR)
        .order_by(Post::ID.asc())
        .fetch_all(counting)
        .await?;
    assert_eq!(counting.count(), 3);
    assert_eq!(posts.len(), 2, "trashed post excluded from parents too");
    assert_eq!(posts[0].id, p1.id);
    assert_eq!(
        posts[0].author().map(|u| u.email.as_str()),
        Some("ada@x.io")
    );
    assert_eq!(
        posts[0].editor().map(|u| u.email.as_str()),
        Some("grace@x.io")
    );
    assert_eq!(posts[1].id, p2.id);
    assert!(posts[1].editor().is_none());

    Ok(())
}

async fn check_lazy_and_multiplicity(
    db: &Database,
    counting: &Counting<'_>,
    ada: &User,
    grace: &User,
    p1: &Post,
    p2: &Post,
) -> relora::Result<()> {
    // Lazy accessors.
    let lazy_posts = ada.posts(db).await?;
    assert_eq!(lazy_posts.len(), 2);
    assert_eq!(p1.author(db).await?.map(|u| u.id), Some(ada.id));
    counting.reset();
    let editor = p2.editor(counting).await?;
    assert!(editor.is_none());
    assert_eq!(counting.count(), 0, "null FK runs no query");

    // Include inside a transaction runs on the same connection.
    let in_tx = db
        .transaction(async |tx| {
            User::query()
                .filter(User::ID.eq(ada.id))
                .include(User::POSTS)
                .fetch_one(tx)
                .await
        })
        .await?;
    assert_eq!(in_tx.posts().len(), 2);

    // has_one multiplicity: second profile for grace.
    Profile::insert(db, NewProfile { user_id: grace.id }).await?;
    let err = User::query()
        .filter(User::ID.eq(grace.id))
        .include(User::PROFILE)
        .fetch_all(db)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");
    let err = grace.profile(db).await.unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");
    // Nested to-one multiplicity: p1's editor (grace) now has
    // two profiles, reached through posts -> editor -> profile.
    let err = User::query()
        .filter(User::ID.eq(ada.id))
        .include(User::POSTS.then(Post::EDITOR.then(User::PROFILE)))
        .fetch_all(db)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");

    Ok(())
}

async fn check_nested(
    db: &Database,
    counting: &Counting<'_>,
    ada: &User,
    grace: &User,
    linus: &User,
    p1: &Post,
    p2: &Post,
) -> relora::Result<()> {
    for (post_id, author_id, body) in [
        (p1.id, grace.id, "first"),
        (p1.id, ada.id, "second"),
        (p1.id, linus.id, "trashed"),
    ] {
        let comment = Comment::insert(
            db,
            NewComment {
                post_id,
                author_id,
                body: body.to_owned(),
            },
        )
        .await?;
        if body == "trashed" {
            Comment::delete_by_id(db, comment.id).await?;
        }
    }

    // Three levels + sibling + top-level: one query per
    // relation in the tree (parents, posts, comments, comment
    // authors, editors, profiles), however many rows.
    counting.reset();
    let users = User::query()
        .include(
            User::POSTS
                .then(Post::COMMENTS.then(Comment::AUTHOR))
                .and(Post::EDITOR),
        )
        .include(User::PROFILE)
        .order_by(User::ID.asc())
        .fetch_all(counting)
        .await?;
    assert_eq!(counting.count(), 6, "batched per level, no N+1");
    let ada_posts = users[0].posts();
    assert_eq!(ada_posts.len(), 2);
    // Soft-deleted comment excluded; primary-key order; each
    // comment carries its author.
    let bodies: Vec<&str> = ada_posts[0]
        .comments()
        .iter()
        .map(|c| c.body.as_str())
        .collect();
    assert_eq!(bodies, vec!["first", "second"]);
    assert_eq!(
        ada_posts[0]
            .comments()
            .iter()
            .map(|c| c.author().map(|a| a.email.as_str()))
            .collect::<Vec<_>>(),
        vec![Some("grace@x.io"), Some("ada@x.io")]
    );
    assert_eq!(ada_posts[0].editor().map(|u| u.id), Some(grace.id));
    assert!(ada_posts[1].comments().is_empty());
    assert!(ada_posts[1].editor().is_none());
    assert!(users[1].posts().is_empty());
    assert_eq!(users[1].profile().map(|p| p.user_id), Some(grace.id));
    assert!(users[2].posts().is_empty() && users[2].profile().is_none());
    assert_eq!(users[2].id, linus.id);

    // Empty intermediate level (linus has no posts): no
    // comments/authors query.
    counting.reset();
    let none = User::query()
        .filter(User::ID.eq(linus.id))
        .include(User::POSTS.then(Post::COMMENTS.then(Comment::AUTHOR)))
        .fetch_all(counting)
        .await?;
    assert_eq!(counting.count(), 2, "parents + posts only");
    assert!(none[0].posts().is_empty());

    // Empty comment level (p2 has none): no author query.
    counting.reset();
    let post = Post::query()
        .filter(Post::ID.eq(p2.id))
        .include(Post::COMMENTS.then(Comment::AUTHOR))
        .fetch_one(counting)
        .await?;
    assert_eq!(counting.count(), 2, "post + comments only");
    assert!(post.comments().is_empty());

    // Self-relation nested to the spec's fixed depth.
    let boss = Employee::insert(db, NewEmployee { manager_id: None }).await?;
    let report = Employee::insert(
        db,
        NewEmployee {
            manager_id: Some(boss.id),
        },
    )
    .await?;
    let sub = Employee::insert(
        db,
        NewEmployee {
            manager_id: Some(report.id),
        },
    )
    .await?;
    counting.reset();
    let boss = Employee::query()
        .filter(Employee::ID.eq(boss.id))
        .include(Employee::REPORTS.then(Employee::REPORTS.then(Employee::MANAGER)))
        .fetch_one(counting)
        .await?;
    assert_eq!(counting.count(), 4, "one query per level");
    assert_eq!(boss.reports()[0].id, report.id);
    assert_eq!(boss.reports()[0].reports()[0].id, sub.id);
    assert_eq!(
        boss.reports()[0].reports()[0].manager().map(|e| e.id),
        Some(report.id)
    );
    Ok(())
}

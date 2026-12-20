//! Shared models + capturing stub executor for the `include`
//! tests. Parent fetches go through `fetch_models`, relation
//! fetches through `fetch_rows`; both pop queued row sets and
//! record `(sql, params)`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;

use relora::Model as DeriveModel;
use relora::core::{Executor, Model, RawRow, Sql, Value};
use relora::jiff::Timestamp;

/// Author with two relations to `Post` plus a profile.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
#[relora(has_many(name = "edited_posts", target = Post, foreign_key = "editor_id"))]
#[relora(has_one(target = Profile, foreign_key = "user_id"))]
pub struct User {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Email.
    pub email: String,
}

/// Soft-deletable post with author/editor/comments relations.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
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

/// Soft-deletable comment on a post, by an author.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
#[relora(belongs_to(name = "post", target = Post, foreign_key = "post_id"))]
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

/// One-to-one profile.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct Profile {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Owner foreign key.
    #[relora(unique)]
    pub user_id: i64,
}

/// Team keyed by `i32`, members referencing it by `i64`: key
/// widths differ across the relation.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "members", target = Member, foreign_key = "team_code"))]
pub struct Team {
    /// Primary key (`i32`).
    #[relora(primary_key)]
    pub code: i32,
}

/// Member referencing `Team` by `i64`.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(belongs_to(name = "team", target = Team, foreign_key = "team_code"))]
pub struct Member {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Team foreign key (`i64`).
    pub team_code: i64,
}

/// Self-relation: manager + reports.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(belongs_to(name = "manager", target = Self, foreign_key = "manager_id"))]
#[relora(has_many(name = "reports", target = Self, foreign_key = "manager_id"))]
pub struct Employee {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Manager foreign key.
    pub manager_id: Option<i64>,
}

pub fn user(id: i64) -> User {
    User {
        id,
        email: format!("user{id}@x.io"),
    }
}

pub fn post(id: i64, author_id: i64, editor_id: Option<i64>) -> Post {
    Post {
        id,
        author_id,
        editor_id,
        title: format!("post{id}"),
        deleted_at: None,
    }
}

pub fn comment(id: i64, post_id: i64, author_id: i64) -> Comment {
    Comment {
        id,
        post_id,
        author_id,
        body: format!("comment{id}"),
        deleted_at: None,
    }
}

pub fn profile(id: i64, user_id: i64) -> Profile {
    Profile { id, user_id }
}

/// Capturing stub: parent fetches go through `fetch_models`,
/// relation fetches through `fetch_rows`; both pop queued row
/// sets and record `(sql, params)`.
#[derive(Default)]
pub struct Stub {
    pub calls: Mutex<Vec<(String, Vec<Value>)>>,
    queued: Mutex<VecDeque<Vec<Vec<Value>>>>,
}

impl Stub {
    pub fn queue<M: Model>(&self, rows: &[M]) {
        self.queued
            .lock()
            .unwrap()
            .push_back(rows.iter().map(Model::values).collect());
    }

    pub fn call(&self, index: usize) -> (String, Vec<Value>) {
        self.calls.lock().unwrap()[index].clone()
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub fn next_rows(&self, sql: &Sql<'_>, params: Vec<Value>) -> Vec<Vec<Value>> {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        self.queued.lock().unwrap().pop_front().unwrap_or_default()
    }
}

impl Executor for Stub {
    fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<M>>> + Send + 'a {
        let rows = self.next_rows(&sql, params);
        std::future::ready(rows.into_iter().map(M::from_values).collect())
    }

    fn execute<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<u64>> + Send + 'a {
        std::future::ready(Ok(0))
    }

    fn fetch_scalar_i64<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Option<i64>>> + Send + 'a {
        std::future::ready(Ok(None))
    }

    fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<RawRow>>> + Send + 'a {
        let rows = self.next_rows(&sql, params);
        std::future::ready(Ok(rows
            .into_iter()
            .map(|values| {
                RawRow::new(
                    values
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| (format!("c{index}"), value))
                        .collect(),
                )
            })
            .collect()))
    }
}

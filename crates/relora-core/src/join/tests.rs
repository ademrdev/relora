//! Join SQL generation, validation, and pair decoding
//! against a capturing stub executor. Behavior against a
//! real Postgres (including left-join NULL semantics and
//! soft-delete matching) is covered by the facade crate's
//! `postgres_joins` integration test; this stub exists only
//! to verify generated SQL/parameters and decoding in core.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;

use super::*;
use crate::error::{Error, Result};
use crate::executor::{Executor, RawRow};
use crate::loaded::Loaded;
use crate::meta::{ColumnFlags, ColumnMeta, ColumnType, TableMeta};
use crate::relation::{Relation, RelationKind, RelationMarker};
use crate::sql::Sql;
use crate::value::{FromValue, Value};

#[derive(Debug, PartialEq)]
pub(super) struct User {
    pub(super) id: i64,
    pub(super) email: String,
    pub(super) org_id: i64,
}

#[derive(Debug, PartialEq)]
pub(super) struct Post {
    pub(super) id: i64,
    pub(super) author_id: i64,
    pub(super) org_id: i64,
    pub(super) title: String,
}

/// Model without a soft-delete column.
#[derive(Debug, PartialEq)]
pub(super) struct Tag {
    pub(super) id: i64,
    pub(super) post_id: i64,
}

macro_rules! column {
    ($name:literal, $field:literal, $flags:expr, $ty:expr) => {
        Column::new(ColumnMeta::with_type($name, $field, $flags, $ty))
    };
}

impl User {
    const ID: Column<Self, i64> = column!("id", "id", ColumnFlags::PRIMARY_KEY, ColumnType::I64);
    const EMAIL: Column<Self, String> =
        column!("email", "email", ColumnFlags::NONE, ColumnType::Text);
    const ORG_ID: Column<Self, i64> =
        column!("org_id", "org_id", ColumnFlags::NONE, ColumnType::I64);
    const DELETED_AT: Column<Self, Option<jiff::Timestamp>> = column!(
        "deleted_at",
        "deleted_at",
        ColumnFlags::NULLABLE.union(ColumnFlags::SOFT_DELETE),
        ColumnType::Timestamp
    );
    const POSTS: Relation<User, Post, UserPosts> = Relation::__from_derive(UserPosts::META);
}

impl Post {
    const ID: Column<Self, i64> = column!("id", "id", ColumnFlags::PRIMARY_KEY, ColumnType::I64);
    const AUTHOR_ID: Column<Self, i64> =
        column!("author_id", "author_id", ColumnFlags::NONE, ColumnType::I64);
    const ORG_ID: Column<Self, i64> =
        column!("org_id", "org_id", ColumnFlags::NONE, ColumnType::I64);
    const TITLE: Column<Self, String> =
        column!("title", "title", ColumnFlags::NONE, ColumnType::Text);
    const DELETED_AT: Column<Self, Option<jiff::Timestamp>> = column!(
        "deleted_at",
        "deleted_at",
        ColumnFlags::NULLABLE.union(ColumnFlags::SOFT_DELETE),
        ColumnType::Timestamp
    );
    const AUTHOR: Relation<Post, User, PostAuthor> = Relation::__from_derive(PostAuthor::META);
}

impl Tag {
    const ID: Column<Self, i64> = column!("id", "id", ColumnFlags::PRIMARY_KEY, ColumnType::I64);
    const POST_ID: Column<Self, i64> =
        column!("post_id", "post_id", ColumnFlags::NONE, ColumnType::I64);
}

pub(super) struct UserPosts;
impl RelationMarker for UserPosts {
    type Slot = Vec<Loaded<Post>>;
    const META: RelationMeta =
        RelationMeta::__from_derive("posts", RelationKind::HasMany, "posts", "author_id", "id");
}

pub(super) struct PostAuthor;
impl RelationMarker for PostAuthor {
    type Slot = Option<Loaded<User>>;
    const META: RelationMeta = RelationMeta::__from_derive(
        "author",
        RelationKind::BelongsTo,
        "users",
        "author_id",
        "id",
    );
}

macro_rules! stub_model {
    ($ty:ty, $table:literal, [$($column:expr),+], $relations:expr, $build:expr) => {
        impl Model for $ty {
            type Pk = i64;
            type New = ();
            type Update = ();
            const TABLE: TableMeta = TableMeta {
                name: $table,
                columns: &[$($column.meta()),+],
            };
            const RELATIONS: &'static [RelationMeta] = $relations;

            fn values(&self) -> Vec<Value> {
                vec![Value::I64(self.id)]
            }
            fn from_values(values: Vec<Value>) -> Result<Self> {
                crate::model::check_value_count(&Self::TABLE, &values)?;
                let build: fn(Vec<Value>) -> Result<Self> = $build;
                build(values)
            }
            fn pk_value(&self) -> Value {
                Value::I64(self.id)
            }
            fn new_values(_new: &Self::New) -> Vec<(&'static str, Value)> {
                Vec::new()
            }
            fn update_values(_update: &Self::Update) -> Vec<(&'static str, Value)> {
                Vec::new()
            }
        }
    };
}

stub_model!(
    User,
    "users",
    [User::ID, User::EMAIL, User::ORG_ID, User::DELETED_AT],
    &[UserPosts::META],
    |values| {
        let mut iter = values.into_iter();
        Ok(User {
            id: FromValue::from_value(iter.next().unwrap_or(Value::Null), "id")?,
            email: FromValue::from_value(iter.next().unwrap_or(Value::Null), "email")?,
            org_id: FromValue::from_value(iter.next().unwrap_or(Value::Null), "org_id")?,
        })
    }
);
stub_model!(
    Post,
    "posts",
    [
        Post::ID,
        Post::AUTHOR_ID,
        Post::ORG_ID,
        Post::TITLE,
        Post::DELETED_AT
    ],
    &[PostAuthor::META],
    |values| {
        let mut iter = values.into_iter();
        Ok(Post {
            id: FromValue::from_value(iter.next().unwrap_or(Value::Null), "id")?,
            author_id: FromValue::from_value(iter.next().unwrap_or(Value::Null), "author_id")?,
            org_id: FromValue::from_value(iter.next().unwrap_or(Value::Null), "org_id")?,
            title: FromValue::from_value(iter.next().unwrap_or(Value::Null), "title")?,
        })
    }
);
stub_model!(Tag, "tags", [Tag::ID, Tag::POST_ID], &[], |values| {
    let mut iter = values.into_iter();
    Ok(Tag {
        id: FromValue::from_value(iter.next().unwrap_or(Value::Null), "id")?,
        post_id: FromValue::from_value(iter.next().unwrap_or(Value::Null), "post_id")?,
    })
});

/// One captured `(sql, params)` call.
pub(super) type Call = (String, Vec<Value>);

/// Capturing stub: queued raw-row/scalar results, recorded
/// calls.
#[derive(Default)]
pub(super) struct Stub {
    pub(super) calls: Mutex<Vec<Call>>,
    pub(super) rows: Mutex<VecDeque<Vec<RawRow>>>,
    pub(super) scalars: Mutex<VecDeque<Option<i64>>>,
}

impl Stub {
    pub(super) fn queue(&self, rows: Vec<Vec<Value>>) {
        self.rows.lock().unwrap().push_back(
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

    pub(super) fn queue_scalar(&self, value: Option<i64>) {
        self.scalars.lock().unwrap().push_back(value);
    }

    pub(super) fn call(&self, index: usize) -> Call {
        self.calls.lock().unwrap()[index].clone()
    }
}

impl Executor for Stub {
    fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<M>>> + Send + 'a {
        std::future::ready(Ok(Vec::new()))
    }

    fn execute<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = Result<u64>> + Send + 'a {
        std::future::ready(Ok(0))
    }

    fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Option<i64>>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        std::future::ready(Ok(self.scalars.lock().unwrap().pop_front().unwrap_or(None)))
    }

    fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<RawRow>>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        std::future::ready(Ok(self
            .rows
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_default()))
    }
}

/// Minimal `block_on`: poll once; stub futures never pend.
pub(super) fn block_on<F: Future>(future: F) -> F::Output {
    use std::task::{Context, Poll};
    let waker = std::task::Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut future = Box::pin(future);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("stub future pended"),
    }
}

pub(super) fn user_values(id: i64) -> Vec<Value> {
    vec![
        Value::I64(id),
        Value::Text(format!("user{id}@example.com")),
        Value::I64(7),
        Value::Null,
    ]
}

pub(super) fn post_values(id: i64, author_id: i64) -> Vec<Value> {
    vec![
        Value::I64(id),
        Value::I64(author_id),
        Value::I64(7),
        Value::Text(format!("post {id}")),
        Value::Null,
    ]
}

pub(super) fn pair_values(user_id: i64, post_id: i64) -> Vec<Value> {
    let mut values = user_values(user_id);
    values.extend(post_values(post_id, user_id));
    values.push(Value::Bool(true)); // t1_present marker
    values
}

/// Left-join row with no match: right columns and the
/// presence marker are all NULL.
pub(super) fn unmatched_values(user_id: i64) -> Vec<Value> {
    let mut values = user_values(user_id);
    values.extend(vec![Value::Null; 6]); // 5 right columns + marker
    values
}

mod decode;
mod sql;

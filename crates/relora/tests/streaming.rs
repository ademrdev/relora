//! `Query::fetch_stream` against the capturing stub executor:
//! SQL shape (filters / soft-delete scope / order / limit /
//! locking), eager invalid-query errors, item order, terminal
//! errors, and early drop. Real row streaming (bounded memory,
//! connection release, mid-stream database errors) is covered
//! by `postgres_streaming.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::future::Future;
use std::task::{Context, Poll};

use common::{Stub, Tag, User, sample_user};
use relora::core::{Error, Executor, Model, ModelStream, RawRow, Sql, Value};

/// Polls once; stub-backed streams never pend.
fn next_item<M>(stream: &mut ModelStream<'_, M>) -> Option<relora::Result<M>> {
    let waker = std::task::Waker::noop();
    let mut cx = Context::from_waker(waker);
    match stream.as_mut().poll_next(&mut cx) {
        Poll::Ready(item) => item,
        Poll::Pending => panic!("stub stream pended"),
    }
}

fn collect<M>(stream: &mut ModelStream<'_, M>) -> Vec<relora::Result<M>> {
    let mut items = Vec::new();
    while let Some(item) = next_item(stream) {
        items.push(item);
    }
    items
}

#[test]
fn fetch_stream_sql_respects_filter_scope_order_limit_lock() {
    let stub = Stub::with_users(&[sample_user(1, "a@x.io", 30), sample_user(2, "b@x.io", 40)]);
    let mut stream = User::query()
        .filter(User::AGE.ge(18))
        .order_by(User::AGE.desc())
        .limit(10)
        .offset(5)
        .for_update()
        .skip_locked()
        .fetch_stream(&stub)
        .unwrap();
    // Nothing executes until first poll (stub records on fetch).
    assert_eq!(stub.call_count(), 0, "stream must be lazy");

    let users: Vec<User> = collect(&mut stream)
        .into_iter()
        .map(|item| item.unwrap())
        .collect();
    assert_eq!(
        users.iter().map(|user| user.id).collect::<Vec<_>>(),
        vec![1, 2],
        "items arrive in result order"
    );

    let (sql, params) = stub.call(0);
    assert!(
        sql.contains("WHERE \"age\" >= $1 AND \"deleted_at\" IS NULL"),
        "filter + soft-delete scope: {sql}"
    );
    assert!(sql.contains("ORDER BY \"age\" DESC"), "{sql}");
    assert!(sql.contains("LIMIT $2 OFFSET $3"), "{sql}");
    assert!(sql.ends_with("FOR UPDATE SKIP LOCKED"), "{sql}");
    assert_eq!(params, vec![Value::I32(18), Value::I64(10), Value::I64(5)]);
}

#[test]
fn fetch_stream_trashed_scopes() {
    let stub = Stub::with_users(&[]);
    let mut stream = User::query().with_trashed().fetch_stream(&stub).unwrap();
    assert!(collect(&mut stream).is_empty());
    let (sql, _) = stub.call(0);
    assert!(!sql.contains("\"deleted_at\" IS"), "with_trashed: {sql}");

    let stub = Stub::with_users(&[]);
    let mut stream = User::query().only_trashed().fetch_stream(&stub).unwrap();
    assert!(collect(&mut stream).is_empty());
    let (sql, _) = stub.call(0);
    assert!(
        sql.contains("\"deleted_at\" IS NOT NULL"),
        "only_trashed: {sql}"
    );
}

#[test]
fn fetch_stream_invalid_query_fails_eagerly() {
    // only_trashed on a model without a soft-delete column:
    // Err from fetch_stream itself, not a stream item, and the
    // executor is never touched.
    let stub = Stub::default();
    let err = Tag::query()
        .only_trashed()
        .fetch_stream(&stub)
        .err()
        .unwrap();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

#[test]
fn fetch_stream_early_drop_is_clean() {
    let stub = Stub::with_users(&[
        sample_user(1, "a@x.io", 30),
        sample_user(2, "b@x.io", 40),
        sample_user(3, "c@x.io", 50),
    ]);
    let mut stream = User::query().fetch_stream(&stub).unwrap();
    assert_eq!(next_item(&mut stream).unwrap().unwrap().id, 1);
    drop(stream);
    // The executor stays usable after an early drop.
    let stub = Stub::with_users(&[sample_user(9, "z@x.io", 60)]);
    let mut stream = User::query().fetch_stream(&stub).unwrap();
    assert_eq!(next_item(&mut stream).unwrap().unwrap().id, 9);
}

/// Executor whose model fetch always fails.
struct Failing;

impl Executor for Failing {
    fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<M>>> + Send + 'a {
        std::future::ready(Err(Error::invalid_query("stub failure")))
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
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<RawRow>>> + Send + 'a {
        std::future::ready(Ok(Vec::new()))
    }
}

#[test]
fn fetch_stream_error_is_one_terminal_item() {
    let mut stream = User::query().fetch_stream(&Failing).unwrap();
    let err = next_item(&mut stream).unwrap().unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert!(next_item(&mut stream).is_none());
    assert!(next_item(&mut stream).is_none(), "stays exhausted");
}

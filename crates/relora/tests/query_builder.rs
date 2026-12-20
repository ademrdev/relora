//! Query builder SQL generation against a capturing stub executor:
//! soft-delete scope, locking, guards, pagination, LIKE escaping.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Stub, Tag, UpdateUser, User, sample_user};
use relora::core::{Condition, Error, Op, Value};

const COLUMNS: &str = "\"id\", \"email\", \"nickname\", \"age\", \"created_at\", \"updated_at\", \"deleted_at\", \"version\"";

#[test]
fn to_sql_soft_delete_scope_and_no_values() {
    let sql = User::query()
        .filter(User::AGE.ge(18))
        .order_by(User::EMAIL.asc())
        .limit(10)
        .offset(20)
        .to_sql()
        .unwrap();
    assert_eq!(
        sql,
        format!(
            "SELECT {COLUMNS} FROM \"relora_p2_users\" \
             WHERE \"age\" >= $1 AND \"deleted_at\" IS NULL \
             ORDER BY \"email\" ASC LIMIT $2 OFFSET $3"
        )
    );
    assert!(!sql.contains("18"), "values must not appear: {sql}");

    let sql = User::query().with_trashed().to_sql().unwrap();
    assert!(!sql.contains("deleted_at\" IS"), "{sql}");

    let sql = User::query().only_trashed().to_sql().unwrap();
    assert!(sql.contains("WHERE \"deleted_at\" IS NOT NULL"), "{sql}");

    // only_trashed on a model without soft-delete is an error.
    let err = Tag::query().only_trashed().to_sql().unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // with_trashed is a harmless no-op there.
    assert!(Tag::query().with_trashed().to_sql().is_ok());
}

#[test]
fn filter_combinators_and_condition_logic() {
    let sql = User::query()
        .filter_if(true, User::AGE.gt(1))
        .filter_if(false, User::AGE.lt(99))
        .filter_opt(Some(User::EMAIL.like("%@x.io")))
        .filter_opt(None)
        .filter(User::NICKNAME.is_null().or(!User::AGE.eq(5)))
        .to_sql()
        .unwrap();
    assert!(
        sql.contains(
            "WHERE \"age\" > $1 AND \"email\" LIKE $2 ESCAPE '\\' \
             AND (\"nickname\" IS NULL OR (NOT \"age\" = $3)) \
             AND \"deleted_at\" IS NULL"
        ),
        "{sql}"
    );
    assert!(!sql.contains("\"age\" <"), "disabled filter leaked: {sql}");
}

#[test]
fn locking_clauses() {
    let sql = User::query().for_update().to_sql().unwrap();
    assert!(sql.ends_with("FOR UPDATE"), "{sql}");
    let sql = User::query().for_share().no_wait().to_sql().unwrap();
    assert!(sql.ends_with("FOR SHARE NOWAIT"), "{sql}");
    // skip_locked alone implies FOR UPDATE.
    let sql = User::query().skip_locked().limit(1).to_sql().unwrap();
    assert!(sql.ends_with("LIMIT $1 FOR UPDATE SKIP LOCKED"), "{sql}");
    // Modifiers survive a later for_share.
    let sql = User::query().skip_locked().for_share().to_sql().unwrap();
    assert!(sql.ends_with("FOR SHARE SKIP LOCKED"), "{sql}");
    // Conflicting modifiers are rejected.
    assert!(User::query().skip_locked().no_wait().to_sql().is_err());
}

#[test]
fn unknown_condition_column_is_rejected() {
    let foreign = Condition::Comparison {
        column: "label", // Tag's column, not User's
        op: Op::Eq,
        value: Value::Text("x".to_owned()),
    };
    let err = User::query().filter(foreign).to_sql().unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
}

#[tokio::test]
async fn fetch_terminals_cap_and_params() {
    let stub = Stub::with_users(&[sample_user(1, "a@x.io", 30)]);
    let user = User::query()
        .filter(User::EMAIL.eq("a@x.io".to_owned()))
        .fetch_one(&stub)
        .await
        .unwrap();
    assert_eq!(user.id, 1);
    let (sql, params) = stub.call(0);
    assert!(sql.contains("LIMIT $2"), "fetch_one caps at 2: {sql}");
    assert_eq!(
        params,
        vec![Value::Text("a@x.io".to_owned()), Value::I64(2)]
    );

    // fetch_optional with two rows is MultipleRows.
    let stub = Stub::with_users(&[sample_user(1, "a@x.io", 30), sample_user(2, "b@x.io", 31)]);
    let err = User::query().fetch_optional(&stub).await.unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");

    // Explicit limit is ignored by single-row fetches (always
    // capped at 2): limit(0) must not make the fetch empty, and
    // limit(1) must not hide duplicates.
    let stub = Stub::with_users(&[sample_user(1, "a@x.io", 30)]);
    let found = User::query().limit(0).fetch_optional(&stub).await.unwrap();
    assert!(found.is_some(), "limit(0) is ignored by fetch_optional");
    let (_, params) = stub.call(0);
    assert_eq!(params, vec![Value::I64(2)]);
    let stub = Stub::with_users(&[sample_user(1, "a@x.io", 30), sample_user(2, "b@x.io", 31)]);
    let err = User::query().limit(1).fetch_one(&stub).await.unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");
}

#[test]
fn null_equality_and_in_list_sql() {
    let sql = User::query()
        .filter(User::NICKNAME.eq(None))
        .to_sql()
        .unwrap();
    assert!(
        sql.contains("WHERE \"nickname\" IS NULL AND \"deleted_at\" IS NULL"),
        "{sql}"
    );
    let sql = User::query()
        .filter(User::NICKNAME.ne(None))
        .to_sql()
        .unwrap();
    assert!(sql.contains("\"nickname\" IS NOT NULL"), "{sql}");
    let sql = User::query()
        .filter(User::NICKNAME.in_list(vec![Some("a".to_owned()), None]))
        .to_sql()
        .unwrap();
    assert!(
        sql.contains("(\"nickname\" IN ($1) OR \"nickname\" IS NULL)"),
        "{sql}"
    );
}

#[tokio::test]
async fn count_and_exists_respect_scope() {
    let stub = Stub::default();
    stub.queue_scalar(Some(42));
    let count = User::query()
        .filter(User::AGE.ge(18))
        .order_by(User::EMAIL.asc())
        .limit(5)
        .count(&stub)
        .await
        .unwrap();
    assert_eq!(count, 42);
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        "SELECT COUNT(*) FROM \"relora_p2_users\" \
         WHERE \"age\" >= $1 AND \"deleted_at\" IS NULL"
    );
    assert_eq!(params, vec![Value::I32(18)]);

    let stub = Stub::default();
    stub.queue_scalar(Some(1));
    assert!(User::query().only_trashed().exists(&stub).await.unwrap());
    let (sql, _) = stub.call(0);
    assert_eq!(
        sql,
        "SELECT 1 FROM \"relora_p2_users\" WHERE \"deleted_at\" IS NOT NULL LIMIT $1"
    );

    let stub = Stub::default();
    stub.queue_scalar(None);
    assert!(!User::query().exists(&stub).await.unwrap());
}

#[tokio::test]
async fn like_helpers_escape_wildcards() {
    let stub = Stub::with_users(&[]);
    User::query()
        .filter(User::EMAIL.contains("100%_\\"))
        .filter(User::EMAIL.starts_with("a_b"))
        .filter(User::NICKNAME.ends_with("%x"))
        .fetch_all(&stub)
        .await
        .unwrap();
    let (sql, params) = stub.call(0);
    assert!(sql.contains("\"email\" LIKE $1 ESCAPE '\\'"), "{sql}");
    assert_eq!(
        params[0],
        Value::Text("%100\\%\\_\\\\%".to_owned()),
        "wildcards and backslash must be escaped"
    );
    assert_eq!(params[1], Value::Text("a\\_b%".to_owned()));
    assert_eq!(params[2], Value::Text("%\\%x".to_owned()));
}

#[tokio::test]
async fn builder_update_guard_and_bumps() {
    // No filter and no allow_all: rejected before any query.
    let stub = Stub::default();
    let err = User::query()
        .update(
            &stub,
            UpdateUser {
                age: Some(40),
                ..UpdateUser::default()
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);

    let stub = Stub {
        affected: 3,
        ..Stub::default()
    };
    let affected = User::query()
        .filter(User::AGE.lt(18))
        .update(
            &stub,
            UpdateUser {
                nickname: Some(None), // tri-state: set NULL
                ..UpdateUser::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(affected, 3);
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        "UPDATE \"relora_p2_users\" SET \"nickname\" = $1, \
         \"updated_at\" = NOW(), \"version\" = \"relora_p2_users\".\"version\" + 1 \
         WHERE \"age\" < $2 AND \"deleted_at\" IS NULL"
    );
    assert_eq!(params, vec![Value::Null, Value::I32(18)]);

    // allow_all permits an unfiltered touch (empty update + bumps).
    let stub = Stub::default();
    User::query()
        .allow_all()
        .update(&stub, UpdateUser::default())
        .await
        .unwrap();
    let (sql, _) = stub.call(0);
    assert!(
        sql.contains(
            "SET \"updated_at\" = NOW(), \"version\" = \"relora_p2_users\".\"version\" + 1 \
                      WHERE \"deleted_at\" IS NULL"
        ),
        "{sql}"
    );

    // Select-only modifiers are rejected, not ignored.
    let stub = Stub::default();
    let err = User::query()
        .filter(User::AGE.gt(1))
        .limit(2)
        .update(&stub, UpdateUser::default())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
}

#[tokio::test]
async fn builder_delete_soft_and_force() {
    let stub = Stub::default();
    let err = User::query().delete(&stub).await.unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);

    // Soft delete stamps deleted_at and only touches live rows,
    // even in with_trashed scope.
    let stub = Stub::default();
    User::query()
        .with_trashed()
        .filter(User::AGE.gt(90))
        .delete(&stub)
        .await
        .unwrap();
    let (sql, _) = stub.call(0);
    assert_eq!(
        sql,
        "UPDATE \"relora_p2_users\" SET \"deleted_at\" = NOW(), \
         \"updated_at\" = NOW(), \"version\" = \"relora_p2_users\".\"version\" + 1 \
         WHERE \"age\" > $1 AND \"deleted_at\" IS NULL"
    );

    // Force delete respects scope: only_trashed purges trash.
    let stub = Stub::default();
    User::query()
        .only_trashed()
        .filter(User::AGE.gt(90))
        .force_delete(&stub)
        .await
        .unwrap();
    let (sql, _) = stub.call(0);
    assert_eq!(
        sql,
        "DELETE FROM \"relora_p2_users\" \
         WHERE \"age\" > $1 AND \"deleted_at\" IS NOT NULL"
    );

    // Non-soft model: delete is a hard DELETE.
    let stub = Stub::default();
    Tag::query()
        .filter(Tag::LABEL.eq("x".to_owned()))
        .delete(&stub)
        .await
        .unwrap();
    let (sql, _) = stub.call(0);
    assert_eq!(sql, "DELETE FROM \"relora_p2_tags\" WHERE \"label\" = $1");
}

#[tokio::test]
async fn offset_page_sql_and_validation() {
    let stub = Stub::default();
    stub.queue_scalar(Some(25));
    stub.queue_users(&[sample_user(11, "k@x.io", 20)]);
    let page = User::query()
        .order_by(User::AGE.desc())
        .page(&stub, 10, 2)
        .await
        .unwrap();
    assert_eq!(page.total, 25);
    assert_eq!(page.page, 2);
    assert_eq!(page.per_page, 10);
    assert_eq!(page.total_pages(), 3);
    assert!(page.has_next_page());
    assert!(page.has_prev_page());
    assert_eq!(page.items.len(), 1);
    let (count_sql, _) = stub.call(0);
    assert!(count_sql.starts_with("SELECT COUNT(*)"), "{count_sql}");
    let (sql, params) = stub.call(1);
    assert!(
        sql.contains("ORDER BY \"age\" DESC, \"id\" ASC LIMIT $1 OFFSET $2"),
        "pk tie-breaker appended: {sql}"
    );
    assert_eq!(params, vec![Value::I64(10), Value::I64(10)]);

    let stub = Stub::default();
    assert!(User::query().page(&stub, 0, 1).await.is_err());
    assert!(User::query().page(&stub, 10, 0).await.is_err());
    // Row locking is rejected for pagination, before any query.
    let err = User::query()
        .for_update()
        .page(&stub, 10, 1)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

#[tokio::test]
async fn cursor_page_flow_and_validation() {
    // First page: order age DESC + pk tie-breaker, fetch per_page+1.
    let stub = Stub::with_users(&[
        sample_user(1, "a@x.io", 40),
        sample_user(2, "b@x.io", 40),
        sample_user(3, "c@x.io", 30),
    ]);
    let page = User::query()
        .order_by(User::AGE.desc())
        .cursor_page(&stub, 2, None)
        .await
        .unwrap();
    assert_eq!(page.items.len(), 2);
    let cursor = page.next_cursor.expect("more rows exist");
    let (sql, params) = stub.call(0);
    assert!(
        sql.contains("ORDER BY \"age\" DESC, \"id\" ASC LIMIT $1"),
        "{sql}"
    );
    assert_eq!(params, vec![Value::I64(3)]);

    // Second page: expanded mixed-direction predicate after (40, 2).
    let stub = Stub::with_users(&[sample_user(3, "c@x.io", 30)]);
    let page = User::query()
        .order_by(User::AGE.desc())
        .cursor_page(&stub, 2, Some(&cursor))
        .await
        .unwrap();
    assert_eq!(page.items.len(), 1);
    assert!(page.next_cursor.is_none());
    let (sql, params) = stub.call(0);
    assert!(
        sql.contains("(\"age\" < $1 OR (\"age\" = $2 AND \"id\" > $3))"),
        "expanded predicate: {sql}"
    );
    assert_eq!(
        params,
        vec![Value::I32(40), Value::I32(40), Value::I64(2), Value::I64(3)]
    );

    // Validation: nullable order column, duplicates, bad cursor,
    // zero page size, cursor from a different ordering.
    let stub = Stub::default();
    assert!(
        User::query()
            .order_by(User::NICKNAME.asc())
            .cursor_page(&stub, 2, None)
            .await
            .is_err()
    );
    assert!(
        User::query()
            .order_by(User::AGE.asc())
            .order_by(User::AGE.desc())
            .cursor_page(&stub, 2, None)
            .await
            .is_err()
    );
    assert!(User::query().cursor_page(&stub, 0, None).await.is_err());
    assert!(
        User::query()
            .order_by(User::AGE.desc())
            .cursor_page(&stub, 2, Some("not-a-cursor!!"))
            .await
            .is_err()
    );
    assert!(
        User::query()
            .order_by(User::AGE.asc())
            .cursor_page(&stub, 2, Some(&cursor))
            .await
            .is_err(),
        "cursor is bound to its ordering"
    );
    // Row locking is rejected for cursor pagination too.
    assert!(
        User::query()
            .for_update()
            .cursor_page(&stub, 2, None)
            .await
            .is_err()
    );
    assert!(
        User::query()
            .skip_locked()
            .cursor_page(&stub, 2, None)
            .await
            .is_err()
    );
    // Oversized cursors are rejected before querying.
    let huge = "A".repeat(4097);
    assert!(
        User::query()
            .cursor_page(&stub, 2, Some(&huge))
            .await
            .is_err()
    );
    assert_eq!(stub.call_count(), 0, "validation happens before querying");
}

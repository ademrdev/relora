//! Join SQL generation tests.

use super::*;

#[test]
fn inner_join_relation_sql() {
    let sql = User::query().inner_join(User::POSTS).to_sql().unwrap();
    assert_eq!(
        sql,
        "SELECT \"t0\".\"id\" AS \"t0_id\", \"t0\".\"email\" AS \"t0_email\", \
         \"t0\".\"org_id\" AS \"t0_org_id\", \"t0\".\"deleted_at\" AS \"t0_deleted_at\", \
         \"t1\".\"id\" AS \"t1_id\", \"t1\".\"author_id\" AS \"t1_author_id\", \
         \"t1\".\"org_id\" AS \"t1_org_id\", \"t1\".\"title\" AS \"t1_title\", \
         \"t1\".\"deleted_at\" AS \"t1_deleted_at\", \
         (\"t0\".\"id\" = \"t1\".\"author_id\") AS \"t1_present\" \
         FROM \"users\" AS \"t0\" INNER JOIN \"posts\" AS \"t1\" \
         ON \"t0\".\"id\" = \"t1\".\"author_id\" AND \"t1\".\"deleted_at\" IS NULL \
         WHERE \"t0\".\"deleted_at\" IS NULL"
    );
}

#[test]
fn left_join_relation_sql_right_trashed_in_on_not_where() {
    let sql = User::query().left_join(User::POSTS).to_sql().unwrap();
    assert!(sql.contains("LEFT JOIN \"posts\" AS \"t1\""), "{sql}");
    // Right soft-delete predicate is in ON (before WHERE), so
    // a trashed right row yields NULLs, not row elimination.
    let on = sql.find(" ON ").unwrap();
    let where_at = sql.find(" WHERE ").unwrap();
    let right_predicate = sql.find("\"t1\".\"deleted_at\" IS NULL").unwrap();
    assert!(on < right_predicate && right_predicate < where_at, "{sql}");
    assert!(
        sql[where_at..].contains("\"t0\".\"deleted_at\" IS NULL"),
        "{sql}"
    );
    assert!(
        !sql[where_at..].contains("\"t1\""),
        "right predicate leaked into WHERE: {sql}"
    );
}

#[test]
fn belongs_to_join_direction() {
    let sql = Post::query().inner_join(Post::AUTHOR).to_sql().unwrap();
    assert!(
        sql.contains(
            "FROM \"posts\" AS \"t0\" INNER JOIN \"users\" AS \"t1\" \
             ON \"t0\".\"author_id\" = \"t1\".\"id\""
        ),
        "{sql}"
    );
}

#[test]
fn explicit_join_on_multiple_equalities_and_self_join() {
    let sql = User::query()
        .inner_join_on(
            User::ID
                .eq_column(Post::AUTHOR_ID)
                .and(User::ORG_ID.eq_column(Post::ORG_ID)),
        )
        .to_sql()
        .unwrap();
    assert!(
        sql.contains(
            "ON \"t0\".\"id\" = \"t1\".\"author_id\" AND \"t0\".\"org_id\" = \"t1\".\"org_id\""
        ),
        "{sql}"
    );
    // Self-join: same table both sides, aliases disambiguate.
    let sql = User::query()
        .left_join_on(User::ID.eq_column(User::ORG_ID))
        .to_sql()
        .unwrap();
    assert!(
        sql.contains("FROM \"users\" AS \"t0\" LEFT JOIN \"users\" AS \"t1\""),
        "{sql}"
    );
    assert!(sql.contains("\"t0\".\"id\" AS \"t0_id\""), "{sql}");
    assert!(sql.contains("\"t1\".\"id\" AS \"t1_id\""), "{sql}");
}

#[test]
fn filters_match_filters_params_and_ordering() {
    let stub = Stub::default();
    stub.queue(vec![pair_values(1, 10)]);
    let pairs = block_on(
        User::query()
            .filter(User::EMAIL.eq("left-secret@example.com".to_owned()))
            .order_by(User::EMAIL.asc())
            .left_join(User::POSTS)
            .match_filter_right(Post::TITLE.contains("match-secret"))
            .filter_right(Post::TITLE.ne("right-secret".to_owned()))
            .order_by_right(Post::TITLE.desc())
            .order_by_left(User::ID.desc())
            .limit(5)
            .offset(2)
            .fetch_all(&stub),
    )
    .unwrap();
    assert_eq!(pairs.len(), 1);
    let (sql, params) = stub.call(0);
    // Match filter renders in ON, right filter in WHERE;
    // placeholders follow render order, values never inline.
    assert!(
        sql.contains("AND \"t1\".\"title\" LIKE $1 ESCAPE '\\'"),
        "{sql}"
    );
    assert!(
        sql.contains(
            "WHERE \"t0\".\"email\" = $2 AND \"t0\".\"deleted_at\" IS NULL \
             AND \"t1\".\"title\" <> $3"
        ),
        "{sql}"
    );
    assert!(
        sql.contains(
            "ORDER BY \"t0\".\"email\" ASC, \"t1\".\"title\" DESC, \"t0\".\"id\" DESC \
             LIMIT $4 OFFSET $5"
        ),
        "{sql}"
    );
    for secret in ["left-secret", "match-secret", "right-secret"] {
        assert!(!sql.contains(secret), "value leaked: {sql}");
    }
    assert_eq!(
        params,
        vec![
            Value::Text("%match-secret%".to_owned()),
            Value::Text("left-secret@example.com".to_owned()),
            Value::Text("right-secret".to_owned()),
            Value::I64(5),
            Value::I64(2),
        ]
    );
}

#[test]
fn soft_delete_scopes_both_sides() {
    // with_trashed_right: no right predicate at all.
    let sql = User::query()
        .left_join(User::POSTS)
        .with_trashed_right()
        .to_sql()
        .unwrap();
    assert!(!sql.contains("\"t1\".\"deleted_at\" IS NULL"), "{sql}");
    // only_trashed_right: IS NOT NULL in ON, left preserved.
    let sql = User::query()
        .left_join(User::POSTS)
        .only_trashed_right()
        .to_sql()
        .unwrap();
    let on = sql.find(" ON ").unwrap();
    let predicate = sql.find("\"t1\".\"deleted_at\" IS NOT NULL").unwrap();
    let where_at = sql.find(" WHERE ").unwrap();
    assert!(on < predicate && predicate < where_at, "{sql}");
    // Left scopes: with_trashed before the join, only_trashed
    // after it.
    let sql = User::query()
        .with_trashed()
        .inner_join(User::POSTS)
        .to_sql()
        .unwrap();
    assert!(!sql.contains("WHERE"), "{sql}");
    let sql = User::query()
        .inner_join(User::POSTS)
        .only_trashed_left()
        .to_sql()
        .unwrap();
    assert!(
        sql.contains("WHERE \"t0\".\"deleted_at\" IS NOT NULL"),
        "{sql}"
    );
    // Right model without soft-delete: no predicate by
    // default, only_trashed_right is an error.
    let sql = Post::query()
        .left_join_on(Post::ID.eq_column(Tag::POST_ID))
        .to_sql()
        .unwrap();
    assert!(!sql.contains("\"t1\".\"deleted_at\""), "{sql}");
    let err = Post::query()
        .left_join_on(Post::ID.eq_column(Tag::POST_ID))
        .only_trashed_right()
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // Left model without soft-delete: only_trashed_left is
    // an error, via the base query's scope check.
    let err = Tag::query()
        .inner_join_on(Tag::POST_ID.eq_column(Post::ID))
        .only_trashed_left()
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
}

#[test]
fn count_and_exists_sql() {
    let stub = Stub::default();
    stub.queue_scalar(Some(3));
    let count = block_on(
        User::query()
            .left_join(User::POSTS)
            .order_by_right(Post::ID.asc())
            .limit(1)
            .count(&stub),
    )
    .unwrap();
    assert_eq!(count, 3);
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        "SELECT COUNT(*) FROM \"users\" AS \"t0\" LEFT JOIN \"posts\" AS \"t1\" \
         ON \"t0\".\"id\" = \"t1\".\"author_id\" AND \"t1\".\"deleted_at\" IS NULL \
         WHERE \"t0\".\"deleted_at\" IS NULL"
    );
    assert!(params.is_empty(), "{params:?}");

    stub.queue_scalar(Some(1));
    let exists = block_on(User::query().inner_join(User::POSTS).exists(&stub)).unwrap();
    assert!(exists);
    let (sql, params) = stub.call(1);
    assert!(sql.starts_with("SELECT 1 FROM"), "{sql}");
    assert!(sql.ends_with("LIMIT $1"), "{sql}");
    assert_eq!(params, vec![Value::I64(1)]);

    stub.queue_scalar(None);
    let exists = block_on(User::query().inner_join(User::POSTS).exists(&stub)).unwrap();
    assert!(!exists);

    // Regression (audit LOW): count/exists ignore limit and
    // offset but still validate them — an out-of-range value
    // is an error, never silently dropped.
    let err = block_on(
        User::query()
            .left_join(User::POSTS)
            .limit(u64::MAX)
            .count(&stub),
    )
    .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    let err = block_on(
        User::query()
            .inner_join(User::POSTS)
            .offset(u64::MAX)
            .exists(&stub),
    )
    .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
}

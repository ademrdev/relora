//! Join pair decoding, terminals, and validation tests.

use super::*;

#[test]
fn decode_pairs_left_none_and_inner() {
    let stub = Stub::default();
    // One matched pair, one unmatched (right + marker NULL).
    stub.queue(vec![pair_values(1, 10), unmatched_values(2)]);
    let pairs = block_on(User::query().left_join(User::POSTS).fetch_all(&stub)).unwrap();
    assert_eq!(pairs[0].0.id, 1);
    assert_eq!(pairs[0].1.as_ref().map(|post| post.id), Some(10));
    assert_eq!(pairs[1].0.id, 2);
    assert_eq!(pairs[1].1, None);

    // Regression (audit MEDIUM): a *matched* right row
    // (marker true) whose primary key is NULL — schema
    // without a PK constraint — is a decode error, never
    // silently None.
    let mut null_pk = user_values(3);
    null_pk.extend(vec![
        Value::Null,
        Value::I64(3),
        Value::I64(7),
        Value::Text("orphan".to_owned()),
        Value::Null,
        Value::Bool(true),
    ]);
    stub.queue(vec![null_pk]);
    let err = block_on(User::query().left_join(User::POSTS).fetch_all(&stub)).unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");

    // Inner join decodes (M, N); an absent marker (which an
    // inner join cannot produce against a real database) is
    // a decode error, not a fabricated pair.
    stub.queue(vec![pair_values(1, 10)]);
    let pairs = block_on(User::query().inner_join(User::POSTS).fetch_all(&stub)).unwrap();
    assert_eq!(pairs[0].1.title, "post 10");
    stub.queue(vec![unmatched_values(1)]);
    let err = block_on(User::query().inner_join(User::POSTS).fetch_all(&stub)).unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");

    // Wrong row width is a decode error naming counts.
    stub.queue(vec![vec![Value::I64(1)]]);
    let err = block_on(User::query().left_join(User::POSTS).fetch_all(&stub)).unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
}

#[test]
fn fetch_one_optional_semantics() {
    let stub = Stub::default();
    stub.queue(vec![]);
    let err = block_on(User::query().left_join(User::POSTS).fetch_one(&stub)).unwrap_err();
    assert!(
        matches!(err, Error::NotFound { ref table } if table == "users"),
        "{err:?}"
    );
    stub.queue(vec![pair_values(1, 10), pair_values(1, 11)]);
    let err = block_on(
        User::query()
            .left_join(User::POSTS)
            .limit(100)
            .fetch_optional(&stub),
    )
    .unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");
    // Explicit limit ignored: capped at two rows.
    let (sql, params) = stub.call(1);
    assert!(sql.ends_with("LIMIT $1"), "{sql}");
    assert_eq!(params, vec![Value::I64(2)]);

    // Offset applies to fetch_one/fetch_optional (only the
    // limit is overridden by the two-row cap): documented
    // and pinned here.
    stub.queue(vec![pair_values(1, 10)]);
    let pair = block_on(
        User::query()
            .inner_join(User::POSTS)
            .limit(100)
            .offset(3)
            .fetch_one(&stub),
    )
    .unwrap();
    assert_eq!(pair.1.id, 10);
    let (sql, params) = stub.call(2);
    assert!(sql.ends_with("LIMIT $1 OFFSET $2"), "{sql}");
    assert_eq!(params, vec![Value::I64(2), Value::I64(3)]);
    stub.queue(vec![]);
    let none = block_on(User::query().inner_join(User::POSTS).fetch_optional(&stub)).unwrap();
    assert!(none.is_none());
}

#[test]
fn validation_rejects_wrong_side_and_forged_metadata() {
    // Right filter naming a left-only column.
    let err = User::query()
        .left_join(User::POSTS)
        .filter_right(User::EMAIL.eq("x@example.com".to_owned()))
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // Left filter naming a right-only column.
    let err = User::query()
        .left_join(User::POSTS)
        .filter_left(Post::TITLE.eq("x".to_owned()))
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // Match filter and ordering are side-checked too.
    let err = User::query()
        .left_join(User::POSTS)
        .match_filter_right(User::EMAIL.is_not_null())
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    let err = User::query()
        .left_join(User::POSTS)
        .order_by_right(User::EMAIL.asc())
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // Forged explicit equality naming a non-column.
    let forged: Column<Post, i64> = Column::new(ColumnMeta::new("nope", "nope"));
    let err = User::query()
        .inner_join_on(User::ID.eq_column(forged))
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // Forged descriptor/marker pairing: metadata does not
    // match the marker.
    let forged_relation: Relation<User, Post, UserPosts> =
        Relation::__from_derive(PostAuthor::META);
    let err = User::query()
        .inner_join(forged_relation)
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // Row locking on the base query is rejected, not dropped.
    let err = User::query()
        .for_update()
        .left_join(User::POSTS)
        .to_sql()
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
}

#[test]
fn debug_is_redacted() {
    let query = User::query()
        .filter(User::EMAIL.eq("debug-secret@example.com".to_owned()))
        .left_join(User::POSTS)
        .filter_right(Post::TITLE.eq("debug-secret-title".to_owned()));
    let debug = format!("{query:?}");
    assert!(!debug.contains("debug-secret"), "{debug}");
    assert!(debug.contains("users"), "{debug}");
    assert!(debug.contains("posts"), "{debug}");
    let on = User::ID.eq_column(Post::AUTHOR_ID);
    assert_eq!(on.pairs(), &[("id", "author_id")]);
    assert!(!format!("{on:?}").contains("secret"));
    assert_eq!(query.kind(), JoinKind::Left);
    assert_eq!(
        User::query().inner_join(User::POSTS).kind(),
        JoinKind::Inner
    );
    assert_eq!(JoinKind::Inner.as_sql(), "INNER JOIN");
    assert_eq!(JoinKind::Left.as_sql(), "LEFT JOIN");
}

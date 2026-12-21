//! SQLite parity: nested include, aggregates/grouped/HAVING,
//! joins, and scalar type round trips.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{
    Comment, NewComment, NewPost, NewScalar, Post, PostAuthorRelation as _,
    PostCommentsRelation as _, Scalar, User, UserPostsRelation as _, new_user_full, setup,
};
use relora_core::count;
use relora_core::jiff::{Timestamp, civil::Date, civil::Time};

async fn seed(db: &relora_sqlite::Database) -> (User, User) {
    let ada = User::insert(db, new_user_full("ada@example.com", "Ada", 36))
        .await
        .unwrap();
    let grace = User::insert(db, new_user_full("grace@example.com", "Grace", 85))
        .await
        .unwrap();
    for (author, title, published) in [
        (ada.id, "first", true),
        (ada.id, "draft", false),
        (grace.id, "compiler", true),
    ] {
        Post::insert(
            db,
            NewPost {
                author_id: author,
                title: title.to_owned(),
                published,
            },
        )
        .await
        .unwrap();
    }
    let first = Post::query()
        .filter(Post::TITLE.eq("first".to_owned()))
        .fetch_one(db)
        .await
        .unwrap();
    for body in ["nice", "great"] {
        Comment::insert(
            db,
            NewComment {
                post_id: first.id,
                body: body.to_owned(),
            },
        )
        .await
        .unwrap();
    }
    (ada, grace)
}

#[tokio::test]
async fn include_nested_and_lazy() {
    let db = setup().await;
    let (ada, _grace) = seed(&db).await;

    let users = User::query()
        .order_by(User::ID.asc())
        .include(User::POSTS.then(Post::COMMENTS))
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(users.len(), 2);
    assert_eq!(users[0].posts().len(), 2);
    let first = users[0]
        .posts()
        .iter()
        .find(|post| post.title == "first")
        .unwrap();
    assert_eq!(first.comments().len(), 2);
    assert_eq!(users[1].posts().len(), 1);
    assert!(users[1].posts()[0].comments().is_empty());

    // belongs_to include + lazy accessor.
    let posts = Post::query()
        .include(Post::AUTHOR)
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(posts.len(), 3);
    assert!(posts.iter().all(|post| post.author().is_some()));
    let lazy = ada.posts(&db).await.unwrap();
    assert_eq!(lazy.len(), 2);
}

#[tokio::test]
async fn aggregates_grouped_having() {
    let db = setup().await;
    seed(&db).await;

    assert_eq!(User::query().count(&db).await.unwrap(), 2);
    assert_eq!(User::query().sum(User::AGE, &db).await.unwrap(), Some(121));
    let avg = User::query().avg(User::AGE, &db).await.unwrap().unwrap();
    assert!((avg - 60.5).abs() < f64::EPSILON);
    assert_eq!(User::query().min(User::AGE, &db).await.unwrap(), Some(36));
    assert_eq!(
        User::query()
            .max(User::EMAIL, &db)
            .await
            .unwrap()
            .as_deref(),
        Some("grace@example.com")
    );
    // min/max over bool and timestamp columns coerce storage.
    assert_eq!(
        Post::query().max(Post::PUBLISHED, &db).await.unwrap(),
        Some(true)
    );
    assert!(
        User::query()
            .max(User::CREATED_AT, &db)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        User::query()
            .count_distinct(User::NICKNAME, &db)
            .await
            .unwrap(),
        2
    );

    // Grouped by author with HAVING + value ordering.
    let grouped = Post::query()
        .group_by(Post::AUTHOR_ID)
        .having(count().ge(1))
        .order_by_value_desc()
        .aggregate(count())
        .fetch(&db)
        .await
        .unwrap();
    assert_eq!(grouped.len(), 2);
    assert_eq!(grouped[0].1, 2);
    assert_eq!(grouped[1].1, 1);

    // Grouped by bool key.
    let by_published = Post::query()
        .group_by(Post::PUBLISHED)
        .count(&db)
        .await
        .unwrap();
    assert_eq!(by_published, vec![(false, 1), (true, 2)]);

    // i64 sum decodes exact i128 via CAST AS TEXT.
    let big_sum = User::query().sum(User::VERSION, &db).await.unwrap();
    assert_eq!(big_sum, Some(2_i128));
}

#[tokio::test]
async fn joins_inner_left_count_exists() {
    let db = setup().await;
    let (_ada, grace) = seed(&db).await;
    // A user with no posts for the left join.
    User::insert(&db, new_user_full("lonely@example.com", "Lonely", 20))
        .await
        .unwrap();

    let pairs = User::query()
        .inner_join(User::POSTS)
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(pairs.len(), 3);
    assert!(pairs.iter().all(|(user, post)| post.author_id == user.id));

    let left = User::query()
        .left_join(User::POSTS)
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(left.len(), 4);
    assert_eq!(left.iter().filter(|(_, post)| post.is_none()).count(), 1);

    assert_eq!(
        User::query()
            .inner_join(User::POSTS)
            .count(&db)
            .await
            .unwrap(),
        3
    );
    assert!(
        User::query()
            .filter(User::ID.eq(grace.id))
            .inner_join(User::POSTS)
            .exists(&db)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn scalar_type_round_trips() {
    let db = setup().await;
    let external_id = uuid::Uuid::from_u128(0x1234_5678_9abc_def0_1234_5678_9abc_def0);
    let inserted = Scalar::insert(
        &db,
        NewScalar {
            flag: true,
            small: -123,
            medium: 456_789,
            big: 9_000_000_000,
            ratio32: 1.25,
            ratio64: -2.5,
            name: "héllo".to_owned(),
            data: vec![0, 1, 2, 255],
            external_id,
            happened_at: "2026-12-21T01:02:03.123456789Z"
                .parse::<Timestamp>()
                .unwrap(),
            day: Date::new(2026, 12, 21).unwrap(),
            at: Time::new(1, 2, 3, 456_000_000).unwrap(),
            payload: serde_json::json!({"a": [1, 2], "b": {"c": true}}),
            note: None,
        },
    )
    .await
    .unwrap();
    assert!(inserted.flag);
    assert_eq!(inserted.small, -123);
    assert_eq!(inserted.big, 9_000_000_000);
    assert_eq!(inserted.ratio32, 1.25);
    assert_eq!(inserted.external_id, external_id);
    assert_eq!(
        inserted.happened_at,
        "2026-12-21T01:02:03.123456789Z"
            .parse::<Timestamp>()
            .unwrap()
    );
    assert_eq!(inserted.day, Date::new(2026, 12, 21).unwrap());
    assert_eq!(inserted.at, Time::new(1, 2, 3, 456_000_000).unwrap());
    assert_eq!(inserted.payload["b"]["c"], serde_json::json!(true));
    assert_eq!(inserted.note, None);

    // Filters bind the same storage forms.
    let found = Scalar::query()
        .filter(Scalar::EXTERNAL_ID.eq(external_id))
        .filter(Scalar::FLAG.eq(true))
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(found.id, inserted.id);
}

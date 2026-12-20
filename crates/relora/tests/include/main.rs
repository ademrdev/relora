//! `include` eager loading + lazy relation methods (Phase 3
//! tasks 3.2/3.3) against a capturing stub executor: batching
//! (one `IN` query per relation, never N+1), empty-parent/
//! no-query, soft-delete filtering, null foreign keys, to-one
//! multiplicity errors, shared keys, and key-width
//! normalization. Nested includes are in `nested.rs`; real
//! Postgres behavior is in `postgres_include.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::Loaded;
use relora::core::{Error, Value};

mod forged;
mod keys;
mod nested;
mod support;

use support::{
    Employee, EmployeeManagerRelation, EmployeeReportsRelation, Member, MemberTeamRelation, Post,
    PostAuthor, PostAuthorRelation, PostEditor, PostEditorRelation, Stub, Team,
    TeamMembersRelation, User, UserEditedPosts, UserEditedPostsRelation, UserPosts,
    UserPostsRelation, UserProfile, UserProfileRelation, post, profile, user,
};

#[tokio::test]
async fn include_has_many_is_one_batched_query() {
    let stub = Stub::default();
    stub.queue(&[user(1), user(2), user(3)]);
    // Fetched in primary-key order, as the ORDER BY guarantees.
    stub.queue(&[post(10, 1, None), post(11, 2, None), post(12, 1, None)]);

    let users: Vec<Loaded<User, (UserPosts,)>> = User::query()
        .include(User::POSTS)
        .fetch_all(&stub)
        .await
        .unwrap();

    // Two queries total for three parents: no N+1.
    assert_eq!(stub.call_count(), 2);
    let (sql, params) = stub.call(1);
    assert!(sql.contains("\"author_id\" IN ($1, $2, $3)"), "{sql}");
    assert!(
        sql.contains("\"deleted_at\" IS NULL"),
        "soft-delete filter: {sql}"
    );
    assert!(
        sql.contains("ORDER BY \"id\" ASC"),
        "deterministic order: {sql}"
    );
    assert_eq!(params, vec![Value::I64(1), Value::I64(2), Value::I64(3)]);

    let titles: Vec<Vec<&str>> = users
        .iter()
        .map(|u| u.posts().iter().map(|p| p.title.as_str()).collect())
        .collect();
    assert_eq!(
        titles,
        vec![vec!["post10", "post12"], vec!["post11"], vec![]]
    );
    // Deref to the model for field access.
    assert_eq!(users[0].email, "user1@x.io");
    assert_eq!(users[0].included_count(), 1);
}

#[tokio::test]
async fn include_multiple_relations_same_target() {
    let stub = Stub::default();
    stub.queue(&[user(1), user(2)]);
    stub.queue(&[post(10, 1, Some(2))]); // posts
    stub.queue(&[post(10, 1, Some(2))]); // edited_posts
    stub.queue(&[profile(100, 2)]); // profile

    let users: Vec<Loaded<User, (UserPosts, UserEditedPosts, UserProfile)>> = User::query()
        .filter(User::ID.gt(0))
        .include(User::POSTS)
        .include(User::EDITED_POSTS)
        .include(User::PROFILE)
        .order_by(User::EMAIL.asc())
        .fetch_all(&stub)
        .await
        .unwrap();

    assert_eq!(stub.call_count(), 4);
    assert_eq!(users[0].posts().len(), 1);
    assert!(users[0].edited_posts().is_empty());
    assert!(users[0].profile().is_none());
    assert!(users[1].posts().is_empty());
    assert_eq!(users[1].edited_posts()[0].id, 10);
    assert_eq!(users[1].profile().map(|p| p.id), Some(100));
    assert_eq!(users[0].included_count(), 3);
}

#[tokio::test]
async fn empty_parent_set_runs_no_relation_query() {
    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let users = User::query()
        .include(User::POSTS)
        .include(User::PROFILE)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert!(users.is_empty());
    assert_eq!(stub.call_count(), 1, "only the parent query");

    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let none = User::query()
        .include(User::POSTS)
        .fetch_optional(&stub)
        .await
        .unwrap();
    assert!(none.is_none());
    assert_eq!(stub.call_count(), 1);

    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let err = User::query()
        .include(User::POSTS)
        .fetch_one(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 1);
}

#[tokio::test]
async fn fetch_one_with_include() {
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    let loaded = User::query()
        .include(User::POSTS)
        .fetch_one(&stub)
        .await
        .unwrap();
    assert_eq!(loaded.id, 1);
    assert_eq!(loaded.posts().len(), 1);
    assert_eq!(stub.call_count(), 2);
}

#[tokio::test]
async fn belongs_to_include_and_null_foreign_key() {
    let stub = Stub::default();
    stub.queue(&[post(10, 1, None), post(11, 2, Some(1))]);
    stub.queue(&[user(1), user(2)]); // authors
    stub.queue(&[user(1)]); // editors (only post 11 has one)

    let posts: Vec<Loaded<Post, (PostAuthor, PostEditor)>> = Post::query()
        .include(Post::AUTHOR)
        .include(Post::EDITOR)
        .fetch_all(&stub)
        .await
        .unwrap();

    assert_eq!(stub.call_count(), 3);
    // Editor keys: null excluded from the IN list.
    let (_, editor_params) = stub.call(2);
    assert_eq!(editor_params, vec![Value::I64(1)]);
    assert_eq!(posts[0].author().map(|u| u.id), Some(1));
    assert!(posts[0].editor().is_none());
    assert_eq!(posts[1].author().map(|u| u.id), Some(2));
    assert_eq!(posts[1].editor().map(|u| u.id), Some(1));
}

#[tokio::test]
async fn all_null_foreign_keys_run_no_query() {
    let stub = Stub::default();
    stub.queue(&[post(10, 1, None), post(11, 1, None)]);
    let posts = Post::query()
        .include(Post::EDITOR)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(stub.call_count(), 1, "only the parent query");
    assert!(posts.iter().all(|p| p.editor().is_none()));
}

#[tokio::test]
async fn has_one_multiple_rows_is_error() {
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[profile(100, 1), profile(101, 1)]);
    let err = User::query()
        .include(User::PROFILE)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::MultipleRows { ref table } if table == "profiles"),
        "{err:?}"
    );
}

#[tokio::test]
async fn belongs_to_multiple_rows_is_error() {
    // Referenced column not unique in the data: two users share
    // the referenced key value.
    let stub = Stub::default();
    stub.queue(&[post(10, 1, None)]);
    stub.queue(&[user(1), user(1)]);
    let err = Post::query()
        .include(Post::AUTHOR)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");
}

#[tokio::test]
async fn parents_sharing_a_key_share_the_relation() {
    let stub = Stub::default();
    stub.queue(&[user(1), user(1)]);
    stub.queue(&[post(10, 1, None)]);
    let users = User::query()
        .include(User::POSTS)
        .fetch_all(&stub)
        .await
        .unwrap();
    // Key deduplicated in the IN list; both parents see the post.
    let (_, params) = stub.call(1);
    assert_eq!(params, vec![Value::I64(1)]);
    assert_eq!(users[0].posts().len(), 1);
    assert_eq!(users[1].posts().len(), 1);
}

#[tokio::test]
async fn key_width_mismatch_still_groups() {
    // has_many: parent key i32, fetched foreign key i64.
    let stub = Stub::default();
    stub.queue(&[Team { code: 7 }, Team { code: 8 }]);
    stub.queue(&[
        Member {
            id: 1,
            team_code: 7,
        },
        Member {
            id: 2,
            team_code: 8,
        },
    ]);
    let teams = Team::query()
        .include(Team::MEMBERS)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(teams[0].members()[0].id, 1);
    assert_eq!(teams[1].members()[0].id, 2);

    // belongs_to: parent foreign key i64, fetched key i32.
    let stub = Stub::default();
    stub.queue(&[Member {
        id: 1,
        team_code: 7,
    }]);
    stub.queue(&[Team { code: 7 }]);
    let members = Member::query()
        .include(Member::TEAM)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(members[0].team().map(|t| t.code), Some(7));
}

#[tokio::test]
async fn lazy_relation_methods() {
    let stub = Stub::default();
    stub.queue(&[post(10, 1, None), post(12, 1, None)]);
    let posts = user(1).posts(&stub).await.unwrap();
    assert_eq!(posts.len(), 2);
    assert_eq!(posts[0].title, "post10");
    assert_eq!(stub.call_count(), 1);
    let (sql, params) = stub.call(0);
    assert!(sql.contains("\"author_id\" IN ($1)"), "{sql}");
    assert!(sql.contains("\"deleted_at\" IS NULL"), "{sql}");
    assert_eq!(params, vec![Value::I64(1)]);

    let stub = Stub::default();
    stub.queue(&[user(1)]);
    let author = post(10, 1, None).author(&stub).await.unwrap();
    assert_eq!(
        author.map(|u| u.email.clone()),
        Some("user1@x.io".to_owned())
    );

    // Null foreign key: no query, None.
    let stub = Stub::default();
    let editor = post(10, 1, None).editor(&stub).await.unwrap();
    assert!(editor.is_none());
    assert_eq!(stub.call_count(), 0);

    // has_one with two rows: error, same as include.
    let stub = Stub::default();
    stub.queue(&[profile(100, 1), profile(101, 1)]);
    let err = user(1).profile(&stub).await.unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");
}

#[tokio::test]
async fn loaded_wrapper_basics() {
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    let loaded = User::query()
        .include(User::POSTS)
        .fetch_one(&stub)
        .await
        .unwrap();
    // Clone shares relation slots; Debug is redacted.
    let cloned = loaded.clone();
    assert_eq!(cloned.posts().len(), 1);
    let debug = format!("{loaded:?}");
    assert!(debug.contains("users"), "{debug}");
    assert!(!debug.contains("user1@x.io"), "{debug}");
    assert_eq!(loaded.model().id, 1);
    assert_eq!(loaded.into_model().email, "user1@x.io");

    // Plain wrap with no relations.
    let plain: Loaded<User> = Loaded::new(user(2));
    assert_eq!(plain.included_count(), 0);
    assert_eq!(plain.id, 2);
}

/// Accessors from another module: the generated trait must be
/// imported, and then wins over the lazy `posts(&db)` reached
/// through `Deref`.
mod elsewhere {
    use relora::Loaded;

    use crate::support::{Post, User, UserPosts, UserPostsRelation};

    pub fn post_titles(user: &Loaded<User, (UserPosts,)>) -> Vec<&str> {
        user.posts()
            .iter()
            .map(|p: &Loaded<Post>| p.title.as_str())
            .collect()
    }
}

#[tokio::test]
async fn accessor_trait_import_from_other_module() {
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    let users = User::query()
        .include(User::POSTS)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(elsewhere::post_titles(&users[0]), vec!["post10"]);
}

#[tokio::test]
async fn self_relation_include_and_lazy() {
    let boss = Employee {
        id: 1,
        manager_id: None,
    };
    let report = Employee {
        id: 2,
        manager_id: Some(1),
    };
    let stub = Stub::default();
    stub.queue(&[boss.clone(), report.clone()]);
    stub.queue(std::slice::from_ref(&report)); // reports
    stub.queue(std::slice::from_ref(&boss)); // managers
    let employees = Employee::query()
        .include(Employee::REPORTS)
        .include(Employee::MANAGER)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(employees[0].reports().len(), 1);
    assert!(employees[0].manager().is_none());
    assert!(employees[1].reports().is_empty());
    assert_eq!(employees[1].manager().map(|e| e.id), Some(1));

    let stub = Stub::default();
    stub.queue(&[report]);
    let reports = boss.reports(&stub).await.unwrap();
    assert_eq!(reports.len(), 1);
}

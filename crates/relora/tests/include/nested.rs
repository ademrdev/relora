//! Nested `include` (Phase 3 task 3.3) against the capturing
//! stub: batched per level (one query per relation in the tree,
//! never N+1 at any depth), empty intermediate levels running
//! no deeper query, soft-delete filtering at every level,
//! to-one multiplicity at nested levels, sibling nested
//! relations via `and`, and self-relation nesting with depth
//! fixed by the spec type. Real Postgres behavior is in
//! `postgres_include.rs`; compile-error cases (non-included
//! nested accessor, duplicate inclusion) are doctests on the
//! facade crate.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::Loaded;
use relora::core::{Error, Value};

use crate::support::{
    Comment, CommentAuthor, CommentAuthorRelation, Employee, EmployeeManager,
    EmployeeManagerRelation, EmployeeReports, EmployeeReportsRelation, Post, PostComments,
    PostCommentsRelation, PostEditor, PostEditorRelation, Stub, User, UserPosts, UserPostsRelation,
    UserProfile, UserProfileRelation, comment, post, profile, user,
};

/// Exact include-set types, aliased to satisfy clippy's
/// type-complexity lint (as user code annotating these would).
type UsersPostsCommentsAuthors = Vec<Loaded<User, (UserPosts<(PostComments<(CommentAuthor,)>,)>,)>>;
/// See [`UsersPostsCommentsAuthors`].
type UsersPostsSiblingsProfile =
    Vec<Loaded<User, (UserPosts<(PostComments, PostEditor)>, UserProfile)>>;
/// See [`UsersPostsCommentsAuthors`].
type UsersPostsEditorProfile = Vec<Loaded<User, (UserPosts<(PostEditor<(UserProfile,)>,)>,)>>;
/// See [`UsersPostsCommentsAuthors`].
type EmployeesReportsReportsManager =
    Vec<Loaded<Employee, (EmployeeReports<(EmployeeReports<(EmployeeManager,)>,)>,)>>;

#[tokio::test]
async fn three_levels_batched_one_query_per_relation() {
    let stub = Stub::default();
    stub.queue(&[user(1), user(2), user(3)]);
    stub.queue(&[post(10, 1, Some(2)), post(11, 2, None), post(12, 1, None)]);
    stub.queue(&[
        comment(100, 10, 2),
        comment(101, 10, 3),
        comment(102, 12, 2),
    ]);
    stub.queue(&[user(2), user(3)]); // comment authors, deduplicated

    let users: UsersPostsCommentsAuthors = User::query()
        .include(User::POSTS.then(Post::COMMENTS.then(Comment::AUTHOR)))
        .fetch_all(&stub)
        .await
        .unwrap();

    // Parents + posts + comments + authors: 4 queries however
    // many rows at each level — no N+1 at any depth.
    assert_eq!(stub.call_count(), 4);
    let (posts_sql, posts_params) = stub.call(1);
    assert_eq!(
        posts_params,
        vec![Value::I64(1), Value::I64(2), Value::I64(3)]
    );
    assert!(posts_sql.contains("\"deleted_at\" IS NULL"), "{posts_sql}");
    // Comments load for every fetched post in one IN list,
    // soft-deleted comments excluded, primary-key order.
    let (comments_sql, comments_params) = stub.call(2);
    assert!(
        comments_sql.contains("\"post_id\" IN ($1, $2, $3)"),
        "{comments_sql}"
    );
    assert!(
        comments_sql.contains("\"deleted_at\" IS NULL"),
        "soft-delete filter at nested level: {comments_sql}"
    );
    assert!(
        comments_sql.contains("ORDER BY \"id\" ASC"),
        "{comments_sql}"
    );
    assert_eq!(
        comments_params,
        vec![Value::I64(10), Value::I64(11), Value::I64(12)]
    );
    // Authors: comment author keys deduplicated (2, 3, 2 -> 2, 3).
    let (authors_sql, authors_params) = stub.call(3);
    assert_eq!(authors_params, vec![Value::I64(2), Value::I64(3)]);
    assert!(
        !authors_sql.contains("deleted_at"),
        "users are not soft-deletable: {authors_sql}"
    );

    // Structure: posts carry comments, comments carry author.
    let first_posts = users[0].posts();
    assert_eq!(
        first_posts.iter().map(|p| p.id).collect::<Vec<_>>(),
        vec![10, 12]
    );
    let first_comments = first_posts[0].comments();
    assert_eq!(
        first_comments.iter().map(|c| c.id).collect::<Vec<_>>(),
        vec![100, 101]
    );
    assert_eq!(
        first_comments
            .iter()
            .map(|c| c.author().map(|a| a.id))
            .collect::<Vec<_>>(),
        vec![Some(2), Some(3)]
    );
    assert_eq!(first_posts[1].comments()[0].author().map(|a| a.id), Some(2));
    // Post with no comments, user with no posts.
    assert!(users[1].posts()[0].comments().is_empty());
    assert!(users[2].posts().is_empty());
    assert_eq!(users[0].included_count(), 1);
    assert_eq!(first_posts[0].included_count(), 1);
}

#[tokio::test]
async fn sibling_nested_relations_with_and() {
    let stub = Stub::default();
    stub.queue(&[user(1), user(2)]);
    stub.queue(&[post(10, 1, Some(2)), post(11, 2, None)]);
    stub.queue(&[comment(100, 10, 2)]); // comments
    stub.queue(&[user(2)]); // editors (null editor key excluded)
    stub.queue(&[profile(100, 2)]); // profiles (top level)

    let users: UsersPostsSiblingsProfile = User::query()
        .include(User::POSTS.then(Post::COMMENTS).and(Post::EDITOR))
        .include(User::PROFILE)
        .fetch_all(&stub)
        .await
        .unwrap();

    // Parents + posts + comments + editors + profiles.
    assert_eq!(stub.call_count(), 5);
    let (_, editor_params) = stub.call(3);
    assert_eq!(editor_params, vec![Value::I64(2)], "null key not bound");
    assert_eq!(users[0].posts()[0].comments().len(), 1);
    assert_eq!(users[0].posts()[0].editor().map(|u| u.id), Some(2));
    assert!(users[1].posts()[0].comments().is_empty());
    assert!(users[1].posts()[0].editor().is_none());
    assert!(users[0].profile().is_none());
    assert_eq!(users[1].profile().map(|p| p.id), Some(100));
}

#[tokio::test]
async fn nested_to_one_chain_with_null_key() {
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, Some(2)), post(11, 1, None)]);
    stub.queue(&[user(2)]); // editors
    stub.queue(&[profile(100, 2)]); // editors' profiles

    let users: UsersPostsEditorProfile = User::query()
        .include(User::POSTS.then(Post::EDITOR.then(User::PROFILE)))
        .fetch_all(&stub)
        .await
        .unwrap();

    assert_eq!(stub.call_count(), 4);
    let editor = users[0].posts()[0].editor().unwrap();
    assert_eq!(editor.id, 2);
    assert_eq!(editor.profile().map(|p| p.id), Some(100));
    assert!(users[0].posts()[1].editor().is_none());
}

#[tokio::test]
async fn empty_intermediate_level_runs_no_deeper_query() {
    // No posts: comments/authors never queried.
    let stub = Stub::default();
    stub.queue(&[user(1), user(2)]);
    stub.queue::<Post>(&[]);
    let users = User::query()
        .include(User::POSTS.then(Post::COMMENTS.then(Comment::AUTHOR)))
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(stub.call_count(), 2, "parents + posts only");
    assert!(users.iter().all(|u| u.posts().is_empty()));

    // Posts but no comments: author level never queried.
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    stub.queue::<Comment>(&[]);
    let users = User::query()
        .include(User::POSTS.then(Post::COMMENTS.then(Comment::AUTHOR)))
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(stub.call_count(), 3, "parents + posts + comments only");
    assert!(users[0].posts()[0].comments().is_empty());

    // All-null nested keys: editor and its profile never queried.
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None), post(11, 1, None)]);
    let users = User::query()
        .include(User::POSTS.then(Post::EDITOR.then(User::PROFILE)))
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(stub.call_count(), 2, "parents + posts only");
    assert!(users[0].posts().iter().all(|p| p.editor().is_none()));

    // No parents at all: only the parent query, nested or not.
    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let users = User::query()
        .include(User::POSTS.then(Post::COMMENTS))
        .fetch_all(&stub)
        .await
        .unwrap();
    assert!(users.is_empty());
    assert_eq!(stub.call_count(), 1);
}

#[tokio::test]
async fn nested_to_one_multiplicity_is_error() {
    // has_one two levels down: two profiles for the author.
    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    stub.queue(&[user(1)]); // authors
    stub.queue(&[profile(100, 1), profile(101, 1)]); // authors' profiles
    let err = User::query()
        .include(User::POSTS.then(Post::AUTHOR.then(User::PROFILE)))
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::MultipleRows { ref table } if table == "profiles"),
        "{err:?}"
    );
    assert_eq!(stub.call_count(), 4);
}

#[tokio::test]
async fn intermediate_multiplicity_stops_deeper_queries() {
    // belongs_to matching two rows: error before the nested
    // profile query runs.
    let stub = Stub::default();
    stub.queue(&[post(10, 1, None)]);
    stub.queue(&[user(1), user(1)]); // authors (duplicated key)
    let err = Post::query()
        .include(Post::AUTHOR.then(User::PROFILE))
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::MultipleRows { ref table } if table == "users"),
        "{err:?}"
    );
    assert_eq!(stub.call_count(), 2, "profile level never queried");
}

#[tokio::test]
async fn self_relation_nested_finite_depth() {
    let boss = Employee {
        id: 1,
        manager_id: None,
    };
    let report = Employee {
        id: 2,
        manager_id: Some(1),
    };
    let other = Employee {
        id: 3,
        manager_id: Some(1),
    };
    let leaf = Employee {
        id: 4,
        manager_id: Some(2),
    };
    let stub = Stub::default();
    stub.queue(std::slice::from_ref(&boss));
    stub.queue(&[report.clone(), other]);
    stub.queue(std::slice::from_ref(&leaf)); // reports of reports
    stub.queue(std::slice::from_ref(&report)); // their managers

    let employees: EmployeesReportsReportsManager = Employee::query()
        .include(Employee::REPORTS.then(Employee::REPORTS.then(Employee::MANAGER)))
        .fetch_all(&stub)
        .await
        .unwrap();

    assert_eq!(stub.call_count(), 4, "one query per level");
    // Level 3 binds both reports' ids in one IN list.
    let (_, params) = stub.call(2);
    assert_eq!(params, vec![Value::I64(2), Value::I64(3)]);
    let reports = employees[0].reports();
    assert_eq!(reports.len(), 2);
    assert_eq!(reports[0].reports()[0].id, 4);
    assert_eq!(reports[0].reports()[0].manager().map(|e| e.id), Some(2));
    assert!(reports[1].reports().is_empty());
}

#[tokio::test]
async fn cyclic_data_loads_exactly_the_spec_depth() {
    // 1 manages 2 and 2 manages 1: the spec fixes the depth,
    // so loading terminates after three manager levels.
    let one = Employee {
        id: 1,
        manager_id: Some(2),
    };
    let two = Employee {
        id: 2,
        manager_id: Some(1),
    };
    let stub = Stub::default();
    stub.queue(std::slice::from_ref(&one));
    stub.queue(std::slice::from_ref(&two));
    stub.queue(std::slice::from_ref(&one));
    stub.queue(std::slice::from_ref(&two));
    let employees = Employee::query()
        .include(Employee::MANAGER.then(Employee::MANAGER.then(Employee::MANAGER)))
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(stub.call_count(), 4);
    let manager = employees[0].manager().unwrap();
    assert_eq!(manager.id, 2);
    let grand = manager.manager().unwrap();
    assert_eq!(grand.id, 1);
    assert_eq!(grand.manager().map(|e| e.id), Some(2));
}

#[tokio::test]
async fn parents_sharing_a_key_share_nested_rows() {
    let stub = Stub::default();
    stub.queue(&[user(1), user(1)]);
    stub.queue(&[post(10, 1, None)]);
    stub.queue(&[comment(100, 10, 1)]);
    let users = User::query()
        .include(User::POSTS.then(Post::COMMENTS))
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(stub.call_count(), 3);
    let (_, posts_params) = stub.call(1);
    assert_eq!(posts_params, vec![Value::I64(1)], "key deduplicated");
    let (_, comments_params) = stub.call(2);
    assert_eq!(comments_params, vec![Value::I64(10)]);
    assert_eq!(users[0].posts()[0].comments().len(), 1);
    assert_eq!(users[1].posts()[0].comments().len(), 1);
}

#[tokio::test]
async fn nested_fetch_one_optional_and_spec_reuse() {
    let spec = User::POSTS.then(Post::COMMENTS);
    assert_eq!(spec.name(), "posts");
    assert_eq!(spec.nested_count(), 1);
    assert!(format!("{spec:?}").contains("IncludeSpec"));

    let stub = Stub::default();
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    stub.queue(&[comment(100, 10, 1)]);
    let loaded = User::query()
        .include(spec.clone())
        .fetch_one(&stub)
        .await
        .unwrap();
    assert_eq!(loaded.posts()[0].comments().len(), 1);
    assert_eq!(stub.call_count(), 3);

    // The cloned spec (and a cloned IncludeQuery) load again.
    stub.queue(&[user(1)]);
    stub.queue(&[post(10, 1, None)]);
    stub.queue(&[comment(100, 10, 1)]);
    let query = User::query().include(spec);
    let users = query.clone().fetch_all(&stub).await.unwrap();
    assert_eq!(users[0].posts()[0].comments().len(), 1);
    assert_eq!(stub.call_count(), 6);

    // fetch_optional with no parent: no relation query at all.
    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let none = User::query()
        .include(User::POSTS.then(Post::COMMENTS))
        .fetch_optional(&stub)
        .await
        .unwrap();
    assert!(none.is_none());
    assert_eq!(stub.call_count(), 1);
}

#[tokio::test]
async fn duplicate_inclusion_is_invalid_query_not_double_load() {
    // Plain + nested same relation: error before any query
    // runs, the parent query included.
    let stub = Stub::default();
    let err = User::query()
        .include(User::POSTS.then(Post::COMMENTS))
        .include(User::POSTS)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0, "no query at all");

    // Same nested relation twice via `and`: likewise.
    let stub = Stub::default();
    let err = User::query()
        .include(User::POSTS.then(Post::COMMENTS).and(Post::COMMENTS))
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);

    // Plain duplicate (3.2 form) is rejected the same way.
    let stub = Stub::default();
    let err = User::query()
        .include(User::POSTS)
        .include(User::POSTS)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

#[tokio::test]
async fn duplicate_inclusion_errors_even_with_empty_parents() {
    // The duplicate check runs before the parent query, so an
    // empty parent set (or a missing fetch_one parent) does
    // not mask it: no query runs at all.
    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let err = User::query()
        .include(User::POSTS)
        .include(User::POSTS.then(Post::COMMENTS))
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);

    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let err = User::query()
        .include(User::POSTS.then(Post::COMMENTS).and(Post::COMMENTS))
        .fetch_optional(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);

    // Duplicate takes precedence over NotFound in fetch_one.
    let stub = Stub::default();
    stub.queue::<User>(&[]);
    let err = User::query()
        .include(User::POSTS)
        .include(User::POSTS)
        .fetch_one(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

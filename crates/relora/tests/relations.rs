//! Relation declarations through the `relora` facade (Phase 3
//! task 3.1): descriptor constants, `Model::RELATIONS`,
//! name/key defaults, self-relations, and explicit non-primary
//! keys. No loading yet — metadata only.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::{Model, Relation, RelationKind, RelationMeta};

/// Author with a renamed primary-key column, so default
/// `local_key` resolution is observable (`user_id`, not `id`).
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "app_users")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
#[relora(has_many(name = "edited_posts", target = Post, foreign_key = "editor_id"))]
#[relora(has_one(target = Profile, foreign_key = "user_id"))]
pub struct User {
    #[relora(primary_key, generated, column = "user_id")]
    /// Field.
    pub id: i64,
    #[relora(unique)]
    /// Field.
    pub email: String,
}

/// Post belonging to a user twice (author and editor), plus a
/// `belongs_to` through a non-primary unique key.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
#[relora(belongs_to(name = "editor", target = User, foreign_key = "editor_id"))]
#[relora(belongs_to(
    name = "reviewer",
    target = User,
    foreign_key = "reviewer_email",
    local_key = "email"
))]
pub struct Post {
    #[relora(primary_key, generated)]
    /// Field.
    pub id: i64,
    /// Field.
    pub author_id: i64,
    /// Field.
    pub editor_id: Option<i64>,
    /// Field.
    pub reviewer_email: Option<String>,
}

/// One-to-one profile; declares no relations of its own.
#[derive(Debug, Clone, PartialEq, Model)]
pub struct Profile {
    #[relora(primary_key, generated)]
    /// Field.
    pub id: i64,
    #[relora(unique)]
    /// Field.
    pub user_id: i64,
}

/// Self-relation: manager (`belongs_to`) and reports (`has_many`),
/// both `target = Self`.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(belongs_to(name = "manager", target = Self, foreign_key = "manager_id"))]
#[relora(has_many(name = "reports", target = Self, foreign_key = "manager_id"))]
pub struct Employee {
    #[relora(primary_key, generated)]
    /// Field.
    pub id: i64,
    /// Field.
    pub manager_id: Option<i64>,
}

/// Qualified target path and defaulted names: `categories`
/// (pluralized) and `category`.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(has_many(target = crate::Article, foreign_key = "category_id"))]
pub struct Category {
    #[relora(primary_key, generated)]
    /// Field.
    pub id: i64,
}

/// Article in a category.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(belongs_to(target = Category, foreign_key = "category_id"))]
pub struct Article {
    #[relora(primary_key, generated)]
    /// Field.
    pub id: i64,
    /// Field.
    pub category_id: i64,
}

#[test]
fn has_many_descriptor_and_defaults() {
    let posts: Relation<User, Post, UserPosts> = User::POSTS;
    assert_eq!(posts.name(), "posts");
    assert_eq!(posts.kind(), RelationKind::HasMany);
    assert_eq!(posts.source_table(), "app_users");
    assert_eq!(posts.target_table(), "posts");
    assert_eq!(posts.foreign_key(), "author_id");
    // Default local_key: source primary-key *column* name.
    assert_eq!(posts.local_key(), "user_id");
    // Same target, second relation under another name/key.
    assert_eq!(User::EDITED_POSTS.foreign_key(), "editor_id");
    assert_eq!(User::EDITED_POSTS.local_key(), "user_id");
}

#[test]
fn has_one_default_name() {
    assert_eq!(User::PROFILE.name(), "profile");
    assert_eq!(User::PROFILE.kind(), RelationKind::HasOne);
    assert_eq!(User::PROFILE.target_table(), "profiles");
    assert_eq!(User::PROFILE.foreign_key(), "user_id");
    assert_eq!(User::PROFILE.local_key(), "user_id");
}

#[test]
fn belongs_to_defaults_and_explicit_local_key() {
    let author: Relation<Post, User, PostAuthor> = Post::AUTHOR;
    assert_eq!(author.kind(), RelationKind::BelongsTo);
    assert_eq!(author.source_table(), "posts");
    assert_eq!(author.target_table(), "app_users");
    assert_eq!(author.foreign_key(), "author_id");
    // Default local_key: target primary-key column, resolved
    // from the target's metadata (renamed to user_id).
    assert_eq!(author.local_key(), "user_id");
    assert_eq!(Post::EDITOR.local_key(), "user_id");
    // Explicit non-primary referenced column.
    assert_eq!(Post::REVIEWER.foreign_key(), "reviewer_email");
    assert_eq!(Post::REVIEWER.local_key(), "email");
}

#[test]
fn relations_slice_matches_descriptors_in_order() {
    let names: Vec<&str> = User::RELATIONS.iter().map(|r| r.name).collect();
    assert_eq!(names, ["posts", "edited_posts", "profile"]);
    assert_eq!(User::RELATIONS[0], User::POSTS.meta());
    assert_eq!(User::RELATIONS[2], User::PROFILE.meta());
    assert_eq!(
        User::relation("edited_posts"),
        Some(&User::EDITED_POSTS.meta())
    );
    assert_eq!(User::relation("author"), None);
    // No declarations: empty slice, lookup misses.
    assert_eq!(Profile::RELATIONS, []);
    assert_eq!(Profile::relation("user"), None);
}

#[test]
fn self_relations() {
    let manager: Relation<Employee, Employee, EmployeeManager> = Employee::MANAGER;
    assert_eq!(manager.kind(), RelationKind::BelongsTo);
    assert_eq!(manager.source_table(), "employees");
    assert_eq!(manager.target_table(), "employees");
    assert_eq!(manager.foreign_key(), "manager_id");
    assert_eq!(manager.local_key(), "id");
    assert_eq!(Employee::REPORTS.kind(), RelationKind::HasMany);
    assert_eq!(Employee::REPORTS.foreign_key(), "manager_id");
    assert_eq!(Employee::RELATIONS.len(), 2);
}

#[test]
fn default_names_pluralize_only_has_many() {
    assert_eq!(Category::ARTICLES.name(), "articles");
    assert_eq!(Category::ARTICLES.local_key(), "id");
    assert_eq!(Article::CATEGORY.name(), "category");
    assert_eq!(Article::CATEGORY.kind(), RelationKind::BelongsTo);
}

#[test]
fn meta_is_plain_const_data() {
    const META: RelationMeta = User::POSTS.meta();
    assert_eq!(META.name, "posts");
    assert!(META.kind.is_to_many());
    assert!(META.kind.foreign_key_on_target());
    assert!(!Post::AUTHOR.kind().foreign_key_on_target());
    // Descriptors are Copy and compare by metadata.
    let copy = User::POSTS;
    assert_eq!(copy, User::POSTS);
    assert_ne!(User::POSTS.meta(), User::EDITED_POSTS.meta());
}

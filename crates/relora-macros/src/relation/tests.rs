//! Parse tests for relation declarations, driven through
//! `parse_model` + `expand_model` like the derive itself.
//! Validation tests are in `tests_validate`, code-generation
//! tests in `tests_codegen`; the helpers here are shared.

use syn::DeriveInput;

use crate::codegen::expand_model;
use crate::parse::{ModelDef, parse_model};
use crate::relation::RelationKindDef;

pub(crate) fn parse(src: &str) -> syn::Result<ModelDef> {
    let input: DeriveInput = syn::parse_str(src).unwrap();
    parse_model(&input)
}

pub(crate) fn err_message(src: &str) -> String {
    match parse(src) {
        Ok(_) => panic!("expected parse error for {src}"),
        Err(err) => err.to_string(),
    }
}

pub(crate) fn expand(src: &str) -> String {
    expand_model(&parse(src).unwrap()).unwrap().to_string()
}

#[test]
fn parses_all_kinds_with_defaults() {
    let model = parse(
        r#"
        #[relora(has_many(target = Post, foreign_key = "author_id"))]
        #[relora(has_one(target = Profile, foreign_key = "user_id"))]
        #[relora(belongs_to(name = "team", target = crate::Team, foreign_key = "team_id", local_key = "code"))]
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
            pub team_id: Option<i64>,
        }
        "#,
    )
    .unwrap();
    assert_eq!(model.relations.len(), 3);
    let (posts, profile, team) = (
        &model.relations[0],
        &model.relations[1],
        &model.relations[2],
    );
    assert_eq!(posts.name, "posts");
    assert!(posts.kind == RelationKindDef::HasMany);
    assert_eq!(posts.foreign_key, "author_id");
    assert_eq!(posts.local_key, None);
    assert_eq!(profile.name, "profile");
    assert!(profile.kind == RelationKindDef::HasOne);
    assert_eq!(team.name, "team");
    assert!(team.kind == RelationKindDef::BelongsTo);
    assert_eq!(team.local_key.as_deref(), Some("code"));
}

#[test]
fn default_names_pluralize_and_handle_self() {
    let model = parse(
        r#"
        #[relora(has_many(target = Category, foreign_key = "parent_id"))]
        #[relora(has_many(target = Self, foreign_key = "manager_id"))]
        #[relora(belongs_to(target = Self, foreign_key = "manager_id"))]
        pub struct Employee {
            #[relora(primary_key)]
            pub id: i64,
            pub manager_id: Option<i64>,
            pub parent_id: Option<i64>,
        }
        "#,
    )
    .unwrap();
    let names: Vec<&str> = model.relations.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["categories", "employees", "employee"]);
    // target = Self is rewritten to the model name for codegen
    // contexts where Self is out of scope.
    let target = &model.relations[1].target;
    assert_eq!(target.segments.len(), 1);
    assert_eq!(target.segments[0].ident.to_string(), "Employee");
}

#[test]
fn rejects_missing_target_and_foreign_key() {
    for (src, needle) in [
        (
            "#[relora(has_many(foreign_key = \"author_id\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "missing target",
        ),
        (
            "#[relora(has_many(target = Post))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "missing foreign_key",
        ),
        (
            "#[relora(belongs_to(name = \"author\"))] \
             struct Post { #[relora(primary_key)] id: i64, author_id: i64 }",
            "missing target",
        ),
        (
            "#[relora(has_one())] struct User { #[relora(primary_key)] id: i64 }",
            "missing target",
        ),
    ] {
        assert!(
            err_message(src).contains(needle),
            "{src}: {}",
            err_message(src)
        );
    }
}

#[test]
fn rejects_unknown_and_duplicate_arguments() {
    for (src, needle) in [
        (
            "#[relora(has_many(target = Post, foreign_key = \"a\", on_delete = \"cascade\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "unknown has_many argument",
        ),
        (
            "#[relora(has_many(target = Post, target = Post, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "duplicate relation argument target",
        ),
        (
            "#[relora(has_many(name = \"a\", name = \"b\", target = Post, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "duplicate relation argument name",
        ),
        (
            "#[relora(has_many(posts, target = Post, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "expected `=`",
        ),
        (
            "#[relora(has_many(foo::target = Post, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "expected `=`",
        ),
        (
            "#[relora(has_many(target = Post, foreign_key = author_id))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "must be a string literal",
        ),
        (
            "#[relora(bogus(target = Post))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "unknown relora attribute",
        ),
    ] {
        assert!(
            err_message(src).contains(needle),
            "{src}: {}",
            err_message(src)
        );
    }
}

#[test]
fn rejects_bad_targets() {
    for (src, needle) in [
        (
            "#[relora(has_many(target = \"Post\", foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "model type path",
        ),
        (
            "#[relora(has_many(target = Vec<Post>, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "generic arguments",
        ),
        (
            "#[relora(has_many(target = i64, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "not a model type",
        ),
        (
            "#[relora(has_many(target = String, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "not a model type",
        ),
    ] {
        assert!(
            err_message(src).contains(needle),
            "{src}: {}",
            err_message(src)
        );
    }
    // Qualified paths pass, even with a scalar-looking tail.
    assert!(
        parse(
            "#[relora(has_many(target = models::String, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64 }"
        )
        .is_ok()
    );
}

#[test]
fn rejects_relation_on_field() {
    for src in [
        "struct User { #[relora(primary_key)] id: i64, \
         #[relora(has_many(target = Post, foreign_key = \"author_id\"))] posts: Vec<Post> }",
        "struct User { #[relora(primary_key)] id: i64, \
         #[relora(belongs_to)] author: User }",
        "struct User { #[relora(primary_key)] id: i64, \
         #[relora(foreign_key = \"author_id\")] author_id: i64 }",
        "struct User { #[relora(primary_key)] id: i64, \
         #[relora(target = Post)] post_id: i64 }",
    ] {
        assert!(
            err_message(src).contains("declared on the struct, not on a field"),
            "{src}: {}",
            err_message(src)
        );
    }
}

#[test]
fn rejects_bare_or_stray_relation_keys_on_struct() {
    for src in [
        "#[relora(has_many)] struct User { #[relora(primary_key)] id: i64 }",
        "#[relora(has_many = Post)] struct User { #[relora(primary_key)] id: i64 }",
        "#[relora(foreign_key = \"author_id\")] struct User { #[relora(primary_key)] id: i64 }",
        "#[relora(target = Post)] struct User { #[relora(primary_key)] id: i64 }",
    ] {
        assert!(
            err_message(src).contains("relations are declared as"),
            "{src}: {}",
            err_message(src)
        );
    }
}

#[test]
fn declarations_combine_with_table_and_each_other() {
    let model = parse(
        r#"
        #[relora(
            table = "app_users",
            has_many(target = Post, foreign_key = "author_id"),
            has_one(target = Profile, foreign_key = "user_id"),
        )]
        pub struct User {
            #[relora(primary_key)]
            pub id: i64,
        }
        "#,
    )
    .unwrap();
    assert_eq!(model.table, "app_users");
    assert_eq!(model.relations.len(), 2);
}

//! Validation tests for relation declarations: duplicate /
//! colliding / reserved names, marker collisions, and bad key
//! columns.

use super::tests::{err_message, parse};

#[test]
fn rejects_duplicate_and_colliding_names() {
    for (src, needle) in [
        // Explicit duplicate.
        (
            "#[relora(has_many(name = \"posts\", target = Post, foreign_key = \"a\"))] \
             #[relora(has_many(name = \"posts\", target = Post, foreign_key = \"b\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "duplicate relation name",
        ),
        // Defaulted name colliding with an explicit one.
        (
            "#[relora(has_many(target = Post, foreign_key = \"a\"))] \
             #[relora(has_one(name = \"posts\", target = Profile, foreign_key = \"b\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "duplicate relation name",
        ),
        // Two defaults from the same target.
        (
            "#[relora(has_many(target = Post, foreign_key = \"a\"))] \
             #[relora(has_many(target = Post, foreign_key = \"b\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "duplicate relation name",
        ),
        // Name collides with a field.
        (
            "#[relora(has_many(name = \"email\", target = Post, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64, email: String }",
            "collides with a field",
        ),
        // Descriptor constant collides with a column constant
        // (field Posts -> POSTS, relation posts -> POSTS).
        (
            "#[relora(has_many(name = \"posts\", target = Post, foreign_key = \"a\"))] \
             struct User { #[relora(primary_key)] id: i64, Posts: i64 }",
            "descriptor constant POSTS collides",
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
fn rejects_reserved_keyword_and_misshapen_names() {
    for (name, needle) in [
        ("query", "reserved"),
        ("values", "reserved"),
        ("relation", "reserved"),
        ("save", "reserved"),
        ("find_by_email", "reserved"),
        ("type", "keyword"),
        ("match", "keyword"),
        ("Posts", "snake_case"),
        ("my-posts", "snake_case"),
        ("_posts", "snake_case"),
        ("9posts", "snake_case"),
        ("", "snake_case"),
    ] {
        let src = format!(
            "#[relora(has_many(name = {name:?}, target = Post, foreign_key = \"a\"))] \
             struct User {{ #[relora(primary_key)] id: i64 }}"
        );
        assert!(
            err_message(&src).contains(needle),
            "{src}: {}",
            err_message(&src)
        );
    }
}

#[test]
fn rejects_bad_key_columns() {
    for (src, needle) in [
        // belongs_to foreign key must be a source column.
        (
            "#[relora(belongs_to(target = User, foreign_key = \"author_id\"))] \
             struct Post { #[relora(primary_key)] id: i64 }",
            "is not a column of this model",
        ),
        // Field name is not the column name when renamed.
        (
            "#[relora(belongs_to(target = User, foreign_key = \"author\"))] \
             struct Post { #[relora(primary_key)] id: i64, \
             #[relora(column = \"author_id\")] author: i64 }",
            "is not a column of this model",
        ),
        // Skipped fields are not columns.
        (
            "#[relora(belongs_to(target = User, foreign_key = \"author_id\"))] \
             struct Post { #[relora(primary_key)] id: i64, \
             #[relora(skip)] author_id: i64 }",
            "is not a column of this model",
        ),
        // has_many explicit local_key must be a source column.
        (
            "#[relora(has_many(target = Post, foreign_key = \"a\", local_key = \"uuid\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "is not a column of this model",
        ),
        // Key shape.
        (
            "#[relora(has_many(target = Post, foreign_key = \"author-id\"))] \
             struct User { #[relora(primary_key)] id: i64 }",
            "invalid foreign_key column name",
        ),
        (
            "#[relora(belongs_to(target = User, foreign_key = \"author_id\", local_key = \"\"))] \
             struct Post { #[relora(primary_key)] id: i64, author_id: i64 }",
            "invalid local_key column name",
        ),
    ] {
        assert!(
            err_message(src).contains(needle),
            "{src}: {}",
            err_message(src)
        );
    }
    // Renamed column referenced by its column name passes.
    assert!(
        parse(
            "#[relora(belongs_to(target = User, foreign_key = \"author_id\"))] \
             struct Post { #[relora(primary_key)] id: i64, \
             #[relora(column = \"author_id\")] author: i64 }"
        )
        .is_ok()
    );
}

#[test]
fn marker_name_collisions_are_rejected() {
    // `posts` generates trait UserPostsRelation; `posts_relation`
    // generates marker UserPostsRelation.
    let err = err_message(
        r#"
        #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
        #[relora(has_many(name = "posts_relation", target = Post, foreign_key = "editor_id"))]
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
        }
        "#,
    );
    assert!(err.contains("marker type"), "{err}");
    // Double underscore collapses in PascalCase: a__b vs a_b.
    let err = err_message(
        r#"
        #[relora(has_many(name = "a__b", target = Post, foreign_key = "author_id"))]
        #[relora(has_many(name = "a_b", target = Post, foreign_key = "editor_id"))]
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
        }
        "#,
    );
    assert!(err.contains("marker type"), "{err}");
}

#[test]
fn loaded_method_names_are_reserved() {
    for name in ["model", "into_model", "clone", "as_ref"] {
        let src = format!(
            r#"
            #[relora(has_many(name = "{name}", target = Post, foreign_key = "author_id"))]
            pub struct User {{
                #[relora(primary_key, generated)]
                pub id: i64,
            }}
            "#
        );
        let err = err_message(&src);
        assert!(err.contains("reserved"), "{name}: {err}");
    }
}

#[test]
fn table_and_relations_names_are_reserved() {
    // Descriptor constants TABLE / RELATIONS would shadow
    // Model::TABLE / Model::RELATIONS.
    for name in ["table", "relations", "value_at", "relation_slot"] {
        let src = format!(
            "#[relora(has_many(name = {name:?}, target = Post, foreign_key = \"a\"))] \
             struct User {{ #[relora(primary_key)] id: i64 }}"
        );
        let err = err_message(&src);
        assert!(err.contains("reserved"), "{name}: {err}");
    }
    // Defaulted names are checked too: belongs_to Table
    // defaults to `table`, has_many Relation to `relations`.
    for (kind, target) in [("belongs_to", "Table"), ("has_many", "Relation")] {
        let src = format!(
            "#[relora({kind}(target = {target}, foreign_key = \"a\"))] \
             struct User {{ #[relora(primary_key)] id: i64, a: i64 }}"
        );
        let err = err_message(&src);
        assert!(err.contains("reserved"), "{kind} {target}: {err}");
    }
}

#[test]
fn fields_named_table_or_relations_are_rejected() {
    // A column constant TABLE / RELATIONS would shadow
    // Model::TABLE / Model::RELATIONS exactly as a relation
    // descriptor would.
    for field in ["table", "relations", "Table", "Relations"] {
        let src = format!("struct User {{ #[relora(primary_key)] id: i64, {field}: String }}");
        let err = err_message(&src);
        assert!(err.contains("would shadow Model::"), "{field}: {err}");
    }
    // Renaming the field keeps the column name available.
    assert!(
        parse(
            "struct User { #[relora(primary_key)] id: i64, \
             #[relora(column = \"table\")] table_name: String }"
        )
        .is_ok()
    );
    // Skipped fields generate no column constant.
    assert!(
        parse(
            "struct User { #[relora(primary_key)] id: i64, \
             #[relora(skip)] table: String }"
        )
        .is_ok()
    );
}

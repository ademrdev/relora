//! Code-generation tests for relation declarations:
//! descriptors, markers, lazy/accessor expansion, and the
//! `Model::RELATIONS` slice.

use super::tests::expand;

#[test]
fn expansion_emits_descriptors_relations_and_asserts() {
    let out = expand(
        r#"
        #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
        #[relora(belongs_to(name = "team", target = Team, foreign_key = "team_code", local_key = "code"))]
        pub struct User {
            #[relora(primary_key, column = "user_id")]
            pub id: i64,
            pub team_code: String,
        }
        "#,
    );
    for needle in [
        "pub const POSTS : :: relora :: core :: Relation < Self , Post , UserPosts >",
        "pub const TEAM : :: relora :: core :: Relation < Self , Team , UserTeam >",
        "RelationKind :: HasMany",
        "RelationKind :: BelongsTo",
        // has_many default local_key = source PK column name.
        "\"author_id\" , \"user_id\"",
        "\"team_code\" , \"code\"",
        "const RELATIONS : & 'static [:: relora :: core :: RelationMeta]",
        "Self :: POSTS . meta ()",
        "Self :: TEAM . meta ()",
        // Target-side columns const-asserted: has_many
        // foreign_key and belongs_to explicit local_key.
        "relation_column_exists (< Post as :: relora :: core :: Model > :: TABLE , \"author_id\" ,)",
        "relation_column_exists (< Team as :: relora :: core :: Model > :: TABLE , \"code\" ,)",
    ] {
        assert!(out.contains(needle), "missing {needle} in {out}");
    }
}

#[test]
fn expansion_without_relations_has_empty_slice() {
    let out = expand("struct User { #[relora(primary_key)] id: i64 }");
    assert!(out.contains("const RELATIONS"), "{out}");
    assert!(!out.contains("Relation <"), "{out}");
    assert!(!out.contains("relation_column_exists"), "{out}");
}

#[test]
fn belongs_to_default_local_key_reads_target_pk() {
    let out = expand(
        r#"
        #[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
        pub struct Post {
            #[relora(primary_key)]
            pub id: i64,
            pub author_id: i64,
        }
        "#,
    );
    assert!(out.contains("primary_key ()"), "{out}");
    // No target-column assert: the default is the PK by
    // construction; instead the target must have a PK at all.
    assert!(!out.contains("relation_column_exists"), "{out}");
    assert!(out.contains("primary_key () . is_some ()"), "{out}");
}

#[test]
fn expands_marker_lazy_and_accessor_trait() {
    let expanded = expand(
        r#"
        #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
        #[relora(has_one(target = Profile, foreign_key = "user_id"))]
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
        }
        "#,
    );
    // Marker types + descriptor carrying the marker.
    assert!(expanded.contains("struct UserPosts"), "{expanded}");
    assert!(expanded.contains("struct UserProfile"), "{expanded}");
    assert!(
        expanded.contains("Relation < Self , Post , UserPosts >"),
        "{expanded}"
    );
    // Lazy methods on the model.
    assert!(expanded.contains("async fn posts"), "{expanded}");
    assert!(expanded.contains("load_relation_many"), "{expanded}");
    assert!(expanded.contains("async fn profile"), "{expanded}");
    assert!(expanded.contains("load_relation_one"), "{expanded}");
    // Eager accessor traits bounded on Includes.
    assert!(expanded.contains("trait UserPostsRelation"), "{expanded}");
    assert!(expanded.contains("Includes < UserPosts"), "{expanded}");
    assert!(expanded.contains("trait UserProfileRelation"), "{expanded}");
}

//! Phase 4.4: building a schema manifest from derived models
//! (the input file for `relora check`).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::core::{ArrayElementType, ColumnType};
use relora::jiff::Timestamp;
use relora::{Model, SchemaManifest, TextEnum, schema_manifest};

/// Account status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TextEnum)]
pub enum Status {
    /// Active account.
    Active,
    /// Archived account.
    Archived,
}

/// A user.
#[derive(Model)]
#[relora(table = "users")]
pub struct User {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Login email.
    #[relora(unique, column = "email_address")]
    pub email: String,
    /// Optional biography.
    pub bio: Option<String>,
    /// Account status (text enum).
    #[relora(text_enum)]
    pub status: Status,
    /// Tags.
    pub tags: Vec<String>,
    /// Avatar bytes.
    pub avatar: Option<Vec<u8>>,
    /// Age with a database default.
    #[relora(default)]
    pub age: i32,
    /// Creation timestamp (managed flag must not break the
    /// manifest JSON round-trip).
    #[relora(created_at)]
    pub created_at: Timestamp,
}

/// A post.
#[derive(Model)]
#[relora(table = "posts")]
pub struct Post {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Author.
    pub author_id: i64,
}

#[test]
fn manifest_from_derived_models() {
    let manifest = SchemaManifest::builder()
        .model::<User>()
        .model::<Post>()
        .build()
        .unwrap();
    assert_eq!(manifest.tables.len(), 2);
    let users = &manifest.tables[0];
    assert_eq!(users.name, "users");
    let by_name = |name: &str| users.columns.iter().find(|c| c.name == name).unwrap();
    assert!(by_name("id").primary_key() && by_name("id").generated());
    assert_eq!(by_name("id").ty, ColumnType::I64);
    assert!(by_name("email_address").unique());
    assert!(by_name("bio").nullable());
    // Text enums record as text.
    assert_eq!(by_name("status").ty, ColumnType::Text);
    assert_eq!(
        by_name("tags").ty,
        ColumnType::Array(ArrayElementType::Text)
    );
    assert_eq!(by_name("avatar").ty, ColumnType::Bytes);
    assert!(by_name("avatar").nullable());
    assert!(by_name("age").has_default());
    assert_eq!(by_name("created_at").ty, ColumnType::Timestamp);

    // JSON round-trips through the file format `relora check`
    // reads.
    let parsed = SchemaManifest::from_json(&manifest.to_json()).unwrap();
    assert_eq!(parsed, manifest);
}

#[test]
fn single_model_manifest() {
    let manifest = schema_manifest::<Post>().unwrap();
    assert_eq!(manifest.tables.len(), 1);
    assert_eq!(manifest.tables[0].name, "posts");
    manifest.validate().unwrap();
}

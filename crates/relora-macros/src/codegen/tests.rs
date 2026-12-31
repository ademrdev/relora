use super::*;
use crate::parse::parse_model;

fn expand(src: &str) -> String {
    let input: syn::DeriveInput = syn::parse_str(src).unwrap();
    let model = parse_model(&input).unwrap();
    expand_model(&model).unwrap().to_string()
}

#[test]
fn expansion_contains_generated_items() {
    let out = expand(
        r"
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
            #[relora(unique)]
            pub email: String,
            pub nickname: Option<String>,
            #[relora(default)]
            pub age: i32,
            #[relora(sensitive)]
            pub password_hash: String,
        }
        ",
    );
    for needle in [
        "NewUser",
        "UpdateUser",
        "find_by_email",
        "EMAIL",
        "PASSWORD_HASH",
        "users",
        "ColumnFlags :: PRIMARY_KEY",
        "<redacted>",
    ] {
        assert!(out.contains(needle), "missing {needle} in expansion");
    }
}

#[test]
fn companion_fields_mirror_field_visibility() {
    let out = expand(
        r"
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
            pub email: String,
            secret: String,
            pub(crate) nickname: Option<String>,
        }
        ",
    );
    // NewUser/UpdateUser: pub stays pub, private stays
    // private, pub(crate) stays pub(crate) — never widened
    // to the struct's pub.
    assert!(out.contains("pub email : String"), "{out}");
    assert!(out.contains("secret : String"), "{out}");
    assert!(!out.contains("pub secret"), "{out}");
    assert!(out.contains("pub (crate) nickname"), "{out}");
}

#[test]
fn expansion_records_column_types_and_nullable_finder() {
    let out = expand(
        r"
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
            #[relora(unique)]
            pub email: Option<String>,
            pub tags: Vec<i64>,
            pub scores: Vec<Option<Uuid>>,
        }
        ",
    );
    assert!(out.contains("ColumnType :: I64"), "{out}");
    assert!(out.contains("ColumnType :: Text"), "{out}");
    assert!(
        out.contains("ColumnType :: Array (:: relora :: core :: ArrayElementType :: I64)"),
        "{out}"
    );
    assert!(
        out.contains("ColumnType :: Array (:: relora :: core :: ArrayElementType :: Uuid)"),
        "{out}"
    );
    // Nullable unique finder takes Option<&str>.
    assert!(out.contains("find_by_email"), "{out}");
    assert!(out.contains("option :: Option < & str >"), "{out}");
}

#[test]
fn column_consts_and_finders_mirror_field_visibility() {
    let out = expand(
        r"
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
            #[relora(unique)]
            secret_email: String,
            #[relora(unique)]
            pub(crate) handle: String,
            pub nickname: Option<String>,
        }
        ",
    );
    // Private field: private const and private finder, even
    // though the struct is pub.
    assert!(out.contains("const SECRET_EMAIL"), "{out}");
    assert!(!out.contains("pub const SECRET_EMAIL"), "{out}");
    assert!(out.contains("async fn find_by_secret_email"), "{out}");
    assert!(!out.contains("pub async fn find_by_secret_email"), "{out}");
    // pub(crate) field: pub(crate) const and finder.
    assert!(out.contains("pub (crate) const HANDLE"), "{out}");
    assert!(out.contains("pub (crate) async fn find_by_handle"), "{out}");
    // pub field stays pub.
    assert!(out.contains("pub const NICKNAME"), "{out}");
    assert!(out.contains("pub const ID"), "{out}");
}

#[test]
fn column_types_exact_paths_and_bytea_array() {
    let out = expand(
        r"
        pub struct Doc {
            #[relora(primary_key)]
            pub id: i64,
            pub blob: Vec<u8>,
            pub chunks: Vec<Option<u8>>,
            pub meta: serde_json::Value,
            pub bare: Value,
            pub custom_text: foo::String,
            pub custom_json: foo::Value,
            pub custom_uuid: foo::Uuid,
            pub when: jiff::Timestamp,
            pub bare_when: Timestamp,
            pub day: jiff::civil::Date,
            pub clock: civil::Time,
            pub via_facade: relora::jiff::Timestamp,
            pub tags: Vec<foo::String>,
        }
        ",
    );
    // Vec<u8> = Bytes; Vec<Option<u8>> = Array(Bytes).
    assert!(out.contains("ColumnType :: Bytes"), "{out}");
    assert!(
        out.contains("ColumnType :: Array (:: relora :: core :: ArrayElementType :: Bytes)"),
        "{out}"
    );
    // serde_json::Value and bare Value record Json; the
    // jiff Timestamp paths (qualified, bare, and through the
    // facade re-export) record Timestamp, and civil
    // Date/Time record Date/Time.
    assert_eq!(out.matches("ColumnType :: Json").count(), 2, "{out}");
    assert_eq!(out.matches("ColumnType :: Timestamp").count(), 3, "{out}");
    assert!(out.contains("ColumnType :: Date"), "{out}");
    assert!(out.contains("ColumnType :: Time"), "{out}");
    // foo::String / foo::Value / foo::Uuid / Vec<foo::String>
    // are custom types: Unknown, never Text/Json/Uuid.
    assert_eq!(out.matches("ColumnType :: Unknown").count(), 4, "{out}");
    assert!(!out.contains("ColumnType :: Text"), "{out}");
    assert!(!out.contains("ColumnType :: Uuid"), "{out}");
}

#[test]
fn raw_identifier_field_expands() {
    let out = expand(
        r"
        pub struct Event {
            #[relora(primary_key, generated)]
            pub id: i64,
            #[relora(unique)]
            pub r#type: String,
        }
        ",
    );
    assert!(out.contains("find_by_type"), "{out}");
    assert!(!out.contains("find_by_r"), "{out}");
    assert!(out.contains("\"type\""), "{out}");
}

#[test]
fn crate_path_override_is_used() {
    let out = expand(
        r#"
        #[relora(crate = "relora_core")]
        struct Item {
            #[relora(primary_key)]
            id: i64,
        }
        "#,
    );
    assert!(out.contains("relora_core :: core :: Model"), "{out}");
    assert!(!out.contains(":: relora :: core"), "{out}");
}

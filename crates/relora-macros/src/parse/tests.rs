use super::*;

fn parse(src: &str) -> syn::Result<ModelDef> {
    let input: DeriveInput = syn::parse_str(src).unwrap();
    parse_model(&input)
}

fn err_message(src: &str) -> String {
    match parse(src) {
        Ok(_) => panic!("expected parse error for {src}"),
        Err(err) => err.to_string(),
    }
}

#[test]
fn parses_full_model() {
    let model = parse(
        r#"
        #[relora(table = "app_users")]
        pub struct User {
            #[relora(primary_key, generated)]
            pub id: i64,
            #[relora(unique, column = "email_address")]
            pub email: String,
            pub nickname: Option<String>,
            #[relora(default)]
            pub age: i32,
            #[relora(created_at)]
            pub created_at: Timestamp,
            #[relora(skip)]
            pub cache: Vec<String>,
        }
        "#,
    )
    .unwrap();
    assert_eq!(model.table, "app_users");
    assert_eq!(model.fields.len(), 6);
    assert!(model.fields[0].primary_key() && model.fields[0].generated());
    assert_eq!(model.fields[1].column, "email_address");
    assert!(model.fields[2].nullable_inner.is_some());
    assert!(model.fields[5].skip());
}

#[test]
fn default_table_name_pluralizes() {
    let model = parse("struct Category { #[relora(primary_key)] id: i64 }").unwrap();
    assert_eq!(model.table, "categories");
}

#[test]
fn rejects_missing_and_composite_primary_keys() {
    assert!(err_message("struct A { id: i64 }").contains("exactly one"),);
    assert!(
        err_message("struct A { #[relora(primary_key)] a: i64, #[relora(primary_key)] b: i64 }")
            .contains("single primary key")
    );
}

#[test]
fn rejects_bad_shapes() {
    assert!(err_message("struct A(i64);").contains("named fields"));
    assert!(err_message("enum A { B }").contains("named fields"));
    assert!(
        err_message("struct A<T> { #[relora(primary_key)] id: i64, x: T }").contains("generic")
    );
}

#[test]
fn rejects_path_attrs_duplicates_and_long_names() {
    // Multi-segment path attributes are not relora flags.
    assert!(
        err_message("struct A { #[relora(foo::primary_key)] id: i64 }")
            .contains("unknown relora field attribute")
    );
    assert!(
        err_message("struct A { #[relora(::primary_key)] id: i64 }")
            .contains("unknown relora field attribute")
    );
    // Duplicate flags, including across separate attributes
    // and the enum/text_enum alias pair.
    assert!(
        err_message("struct A { #[relora(primary_key, primary_key)] id: i64 }")
            .contains("duplicate relora attribute")
    );
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, \
             #[relora(unique)] #[relora(unique)] email: String }"
        )
        .contains("duplicate relora attribute")
    );
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, \
             #[relora(text_enum, r#enum)] status: Status }"
        )
        .contains("duplicate relora attribute")
    );
    // Identifiers over 63 bytes are rejected at derive time.
    let long_table = "a".repeat(64);
    assert!(
        err_message(&format!(
            "#[relora(table = \"{long_table}\")] struct A {{ #[relora(primary_key)] id: i64 }}"
        ))
        .contains("63 bytes")
    );
    let long_column = "b".repeat(64);
    assert!(
        err_message(&format!(
            "struct A {{ #[relora(primary_key)] id: i64, \
             #[relora(column = \"{long_column}\")] x: i64 }}"
        ))
        .contains("63 bytes")
    );
    let long_field = "c".repeat(64);
    assert!(
        err_message(&format!(
            "struct A {{ #[relora(primary_key)] id: i64, {long_field}: i64 }}"
        ))
        .contains("63 bytes")
    );
}

#[test]
fn rejects_non_timestamp_temporal_types() {
    // Civil/zoned datetimes (and in Option/Vec) are
    // rejected: only jiff::Timestamp maps to TIMESTAMPTZ.
    for src in [
        "struct A { #[relora(primary_key)] id: i64, at: DateTime }",
        "struct A { #[relora(primary_key)] id: i64, at: Option<jiff::civil::DateTime> }",
        "struct A { #[relora(primary_key)] id: i64, at: Vec<civil::DateTime> }",
        "struct A { #[relora(primary_key)] id: i64, at: jiff::ZonedDateTime }",
        "struct A { #[relora(primary_key)] id: i64, at: Option<Vec<ZonedDateTime>> }",
        "struct A { #[relora(primary_key)] id: i64, #[relora(created_at)] at: DateTime }",
        "struct A { #[relora(primary_key)] id: i64, #[relora(soft_delete)] at: Option<DateTime> }",
    ] {
        assert!(
            err_message(src).contains("jiff::Timestamp"),
            "{src}: {}",
            err_message(src)
        );
    }
    // Legacy naive names point at their jiff replacements.
    for (src, needle) in [
        (
            "struct A { #[relora(primary_key)] id: i64, x: NaiveDate }",
            "jiff::civil::Date",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: Vec<NaiveTime> }",
            "jiff::civil::Time",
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
fn rejects_unsupported_field_types() {
    // Nested Option.
    assert!(
        err_message("struct A { #[relora(primary_key)] id: i64, x: Option<Option<i64>> }")
            .contains("Option<Option<T>>")
    );
    assert!(
        err_message("struct A { #[relora(primary_key)] id: i64, x: Vec<Option<Option<i64>>> }")
            .contains("Vec<Option<Option<T>>>")
    );
    // text_enum on Vec<T> / Option<Vec<T>>.
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, #[relora(text_enum)] s: Vec<Status> }"
        )
        .contains("text_enum cannot be used on Vec<T>")
    );
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, #[relora(text_enum)] s: Option<Vec<Status>> }"
        )
        .contains("text_enum cannot be used on Vec<T>")
    );
    // Detectably unsupported types get a clear derive error.
    for (src, needle) in [
        (
            "struct A { #[relora(primary_key)] id: i64, x: u32 }",
            "unsupported field type u32",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: u8 }",
            "unsupported field type u8",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: NaiveDateTime }",
            "naive datetimes are not supported",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: Vec<u32> }",
            "unsupported array element type u32",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: Vec<Vec<i64>> }",
            "nested arrays",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: HashMap<String, i64> }",
            "HashMap",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: &'static str }",
            "unsupported field type",
        ),
        (
            "struct A { #[relora(primary_key)] id: i64, x: [u8; 4] }",
            "unsupported field type",
        ),
    ] {
        assert!(
            err_message(src).contains(needle),
            "{src}: {}",
            err_message(src)
        );
    }
    // Supported shapes still parse: BYTEA/BYTEA[], arrays of
    // nullable scalars, custom types, skip with any type.
    for src in [
        "struct A { #[relora(primary_key)] id: i64, x: Vec<u8>, y: Vec<Option<u8>> }",
        "struct A { #[relora(primary_key)] id: i64, x: Option<Vec<Option<String>>> }",
        "struct A { #[relora(primary_key)] id: i64, x: MyCustom, y: Vec<MyCustom> }",
        "struct A { #[relora(primary_key)] id: i64, x: foo::String }",
        // known_unsupported is exact-path only: custom types
        // sharing a last segment with std types are allowed.
        "struct A { #[relora(primary_key)] id: i64, x: my::Duration, y: my::Box, z: Vec<my::Decimal> }",
        "struct A { #[relora(primary_key)] id: i64, x: my::HashMap }",
        "struct A { #[relora(primary_key)] id: i64, #[relora(skip)] x: HashMap<String, i64> }",
        "struct A { #[relora(primary_key)] id: i64, #[relora(text_enum)] s: Option<Status> }",
    ] {
        assert!(parse(src).is_ok(), "{src}");
    }
}

#[test]
fn rejects_bad_attributes_and_types() {
    assert!(
        err_message("struct A { #[relora(primary_key, bogus)] id: i64 }")
            .contains("unknown relora field attribute")
    );
    assert!(
        err_message("#[relora(bogus = \"x\")] struct A { #[relora(primary_key)] id: i64 }")
            .contains("unknown relora attribute")
    );
    assert!(
        err_message("struct A { #[relora(primary_key)] id: Option<i64> }")
            .contains("cannot be Option")
    );
    assert!(
        err_message("struct A { #[relora(primary_key)] id: f64 }").contains("primary key type")
    );
    assert!(
        err_message("struct A { #[relora(primary_key)] id: i64, #[relora(version)] v: String }")
            .contains("version field")
    );
    assert!(
        err_message("struct A { #[relora(primary_key)] id: i64, #[relora(soft_delete)] d: i64 }")
            .contains("soft_delete field")
    );
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, #[relora(column = \"id\")] other: i64 }"
        )
        .contains("duplicate column")
    );
    assert!(
        err_message("struct A { #[relora(primary_key, generated, default)] id: i64 }")
            .contains("mutually exclusive")
    );
    // skip combines with nothing, including sensitive/column.
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, #[relora(skip, sensitive)] x: String }"
        )
        .contains("skip cannot be combined")
    );
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, \
             #[relora(skip, column = \"x\")] y: String }"
        )
        .contains("skip cannot be combined")
    );
    // unique on managed fields is rejected.
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, \
             #[relora(unique, created_at)] created_at: Timestamp }"
        )
        .contains("unique cannot be combined with managed")
    );
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, \
             #[relora(unique, generated)] code: i64 }"
        )
        .contains("unique cannot be combined with managed")
    );
    // created_at/updated_at cannot be Option.
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, \
             #[relora(created_at)] created_at: Option<Timestamp> }"
        )
        .contains("not Option")
    );
    assert!(
        err_message(
            "struct A { #[relora(primary_key)] id: i64, \
             #[relora(updated_at)] updated_at: Option<Timestamp> }"
        )
        .contains("not Option")
    );
}
#[test]
fn rejects_generated_managed_and_canonical_std_paths() {
    // Canonical std paths of unsupported types are rejected.
    for src in [
        "struct A { #[relora(primary_key)] id: i64, x: std::time::Duration }",
        "struct A { #[relora(primary_key)] id: i64, x: std::collections::HashMap<String, i64> }",
        "struct A { #[relora(primary_key)] id: i64, x: Vec<std::boxed::Box<i64>> }",
    ] {
        assert!(
            err_message(src).contains("unsupported"),
            "{src}: {}",
            err_message(src)
        );
    }
    // generated cannot combine with managed lifecycle attrs.
    for src in [
        "struct A { #[relora(primary_key)] id: i64, #[relora(generated, created_at)] at: Timestamp }",
        "struct A { #[relora(primary_key)] id: i64, #[relora(generated, updated_at)] at: Timestamp }",
        "struct A { #[relora(primary_key)] id: i64, #[relora(generated, soft_delete)] at: Option<Timestamp> }",
        "struct A { #[relora(primary_key)] id: i64, #[relora(generated, version)] v: i64 }",
    ] {
        assert!(
            err_message(src).contains("generated cannot be combined with managed"),
            "{src}: {}",
            err_message(src)
        );
    }
}

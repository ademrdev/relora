use super::*;

#[test]
fn scalar_type_mapping() {
    for (udt, expected) in [
        ("bool", ColumnType::Bool),
        ("int2", ColumnType::I16),
        ("int4", ColumnType::I32),
        ("int8", ColumnType::I64),
        ("float4", ColumnType::F32),
        ("float8", ColumnType::F64),
        ("text", ColumnType::Text),
        ("varchar", ColumnType::Text),
        ("bpchar", ColumnType::Text),
        ("bytea", ColumnType::Bytes),
        ("uuid", ColumnType::Uuid),
        ("timestamptz", ColumnType::Timestamp),
        ("date", ColumnType::Date),
        ("time", ColumnType::Time),
        ("jsonb", ColumnType::Json),
        // Deliberate non-matches.
        ("timestamp", ColumnType::Unknown),
        ("timetz", ColumnType::Unknown),
        ("json", ColumnType::Unknown),
        ("numeric", ColumnType::Unknown),
        ("inet", ColumnType::Unknown),
        ("mood", ColumnType::Unknown), // real enum type
    ] {
        assert_eq!(
            map_pg_type(udt, "U", Some("pg_catalog"), None, None, 0),
            expected,
            "{udt}"
        );
    }
}

/// Regression (audit MEDIUM): a user-schema type
/// shadowing a builtin name never maps as the builtin,
/// scalar or array element.
#[test]
fn shadow_types_do_not_map_as_builtins() {
    for namespace in [Some("app"), Some("public"), None] {
        assert_eq!(
            map_pg_type("int8", "U", namespace, None, None, 0),
            ColumnType::Unknown,
            "{namespace:?}"
        );
        assert_eq!(
            map_pg_type("text", "U", namespace, None, None, 0),
            ColumnType::Unknown,
            "{namespace:?}"
        );
    }
    // Array type in pg_catalog but element shadowed.
    assert_eq!(
        map_pg_type(
            "_int8",
            "A",
            Some("pg_catalog"),
            Some("int8"),
            Some("app"),
            1
        ),
        ColumnType::Unknown
    );
    // Array of a shadow: the array type lives in the
    // shadow's schema and the element is the shadow —
    // still Unknown, via the element check.
    assert_eq!(
        map_pg_type("_int8", "A", Some("app"), Some("int8"), Some("app"), 1),
        ColumnType::Unknown
    );
    // Element namespace missing entirely: Unknown.
    assert_eq!(
        map_pg_type("_int8", "A", Some("app"), Some("int8"), None, 1),
        ColumnType::Unknown
    );
}

/// Regression (audit HIGH): an array of a domain maps
/// by its resolved element type. The array type itself
/// (`app._score`) lives in the domain's schema, not
/// `pg_catalog`, so the shadow guard must not reject
/// it before the array branch — only the element
/// namespace is checked.
#[test]
fn array_of_domain_maps_by_element_type() {
    assert_eq!(
        map_pg_type(
            "_score",
            "A",
            Some("app"),
            Some("int8"),
            Some("pg_catalog"),
            1
        ),
        ColumnType::Array(ArrayElementType::I64)
    );
    assert_eq!(
        map_pg_type(
            "_label",
            "A",
            Some("public"),
            Some("text"),
            Some("pg_catalog"),
            1
        ),
        ColumnType::Array(ArrayElementType::Text)
    );
    // Multi-dimensional domain arrays still never match.
    assert_eq!(
        map_pg_type(
            "_score",
            "A",
            Some("app"),
            Some("int8"),
            Some("pg_catalog"),
            2
        ),
        ColumnType::Unknown
    );
}

#[test]
fn array_type_mapping() {
    assert_eq!(
        map_pg_type(
            "_int8",
            "A",
            Some("pg_catalog"),
            Some("int8"),
            Some("pg_catalog"),
            1
        ),
        ColumnType::Array(ArrayElementType::I64)
    );
    assert_eq!(
        map_pg_type(
            "_varchar",
            "A",
            Some("pg_catalog"),
            Some("varchar"),
            Some("pg_catalog"),
            1
        ),
        ColumnType::Array(ArrayElementType::Text)
    );
    assert_eq!(
        map_pg_type(
            "_timestamptz",
            "A",
            Some("pg_catalog"),
            Some("timestamptz"),
            Some("pg_catalog"),
            1
        ),
        ColumnType::Array(ArrayElementType::Timestamp)
    );
    assert_eq!(
        map_pg_type(
            "_jsonb",
            "A",
            Some("pg_catalog"),
            Some("jsonb"),
            Some("pg_catalog"),
            1
        ),
        ColumnType::Array(ArrayElementType::Json)
    );
    // Multi-dimensional and unmapped elements never match.
    assert_eq!(
        map_pg_type(
            "_int8",
            "A",
            Some("pg_catalog"),
            Some("int8"),
            Some("pg_catalog"),
            2
        ),
        ColumnType::Unknown
    );
    assert_eq!(
        map_pg_type(
            "_numeric",
            "A",
            Some("pg_catalog"),
            Some("numeric"),
            Some("pg_catalog"),
            1
        ),
        ColumnType::Unknown
    );
}

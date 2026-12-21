//! `test_db` unit tests: guard, schema names, setup
//! refusal without connecting.

use super::*;

#[test]
fn guard_accepts_test_token_names() {
    for name in [
        "relora_test",
        "test",
        "test_db",
        "my-test-db",
        "app.test",
        "TEST",
        "Test_Production",
    ] {
        assert!(check_guard(Some(name), false).is_ok(), "{name}");
    }
}

#[test]
fn guard_refuses_substring_and_non_test_names() {
    for name in [
        Some("production"),
        Some("postgres"),
        Some("latest_production"),
        Some("contest"),
        Some("testing"),
        Some("mytestdb"),
        Some("test2"),
        Some("attest"),
        // Non-ASCII segments never satisfy the guard.
        Some("test_é"),
        Some("é_test"),
        Some("tést"),
        Some("testé_db"),
        None,
    ] {
        assert!(
            matches!(check_guard(name, false), Err(Error::UnsafeDatabase { .. })),
            "{name:?}"
        );
    }
}

#[test]
fn guard_override_allows_anything() {
    assert!(check_guard(Some("production"), true).is_ok());
    assert!(check_guard(None, true).is_ok());
}

#[test]
fn schema_name_validation() {
    assert!(validate_schema_name("my_schema1").is_ok());
    for bad in [
        "public",
        "PUBLIC",
        "Public",
        "pg_catalog",
        "Pg_Catalog",
        "pg_temp",
        "PG_temp",
        "information_schema",
        "INFORMATION_SCHEMA",
        "has-dash",
        "has space",
        "",
    ] {
        assert!(validate_schema_name(bad).is_err(), "{bad:?}");
    }
    assert!(validate_schema_name(&"a".repeat(64)).is_err());
}

#[test]
fn generated_schema_names_are_unique_and_valid() {
    let first = generate_schema_name();
    let second = generate_schema_name();
    assert_ne!(first, second);
    assert!(first.starts_with("relora_test_"));
    assert!(validate_schema_name(&first).is_ok());
}

#[tokio::test]
async fn setup_refuses_unsafe_url_without_connecting() {
    // Unroutable host: if the guard did not run first, this
    // would fail with a connection error instead.
    let err = TestDb::builder()
        .url("postgres://user:pass@127.0.0.1:1/production")
        .setup()
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::UnsafeDatabase { ref database } if database.as_deref() == Some("production")),
        "{err:?}"
    );
    assert!(!err.to_string().contains("pass"), "no URL echo: {err}");
}

#[tokio::test]
async fn setup_rejects_malformed_url_without_echo() {
    let err = TestDb::builder()
        .url("not a url with secret-password")
        .setup()
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidConfig(_)), "{err:?}");
    assert!(!err.to_string().contains("secret-password"));
}

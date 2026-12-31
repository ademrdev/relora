use super::*;

#[test]
fn constraint_kind_from_sqlstate() {
    assert_eq!(
        ConstraintKind::from_sqlstate("23505"),
        Some(ConstraintKind::Unique)
    );
    assert_eq!(
        ConstraintKind::from_sqlstate("23503"),
        Some(ConstraintKind::ForeignKey)
    );
    assert_eq!(
        ConstraintKind::from_sqlstate("23502"),
        Some(ConstraintKind::NotNull)
    );
    assert_eq!(
        ConstraintKind::from_sqlstate("23514"),
        Some(ConstraintKind::Check)
    );
    assert_eq!(
        ConstraintKind::from_sqlstate("23P01"),
        Some(ConstraintKind::Exclusion)
    );
    assert_eq!(
        ConstraintKind::from_sqlstate("23000"),
        Some(ConstraintKind::Other)
    );
    assert_eq!(ConstraintKind::from_sqlstate("42P01"), None);
    assert_eq!(ConstraintKind::from_sqlstate(""), None);
}

#[test]
fn database_display_and_debug_are_sanitized() {
    let secret = "duplicate key value (email)=(victim@example.com)";
    let err = Error::Database(Box::new(DatabaseError {
        operation: "insert row".to_owned(),
        sqlstate: Some("23505".to_owned()),
        constraint: Some("users_email_key".to_owned()),
        table: Some("users".to_owned()),
        column: None,
        source: Some(Box::new(std::io::Error::other(secret))),
    }));
    let display = err.to_string();
    assert!(display.contains("SQLSTATE 23505"), "{display}");
    assert!(display.contains("users_email_key"), "{display}");
    assert!(!display.contains("victim@example.com"), "{display}");
    let debug = format!("{err:?}");
    assert!(!debug.contains("victim@example.com"), "{debug}");
    assert!(debug.contains("<redacted driver error>"), "{debug}");
    // Source remains available on explicit opt-in.
    let source = std::error::Error::source(&err).expect("source present");
    let inner = std::error::Error::source(source).expect("inner source present");
    assert!(inner.to_string().contains("victim@example.com"));
}

#[test]
fn constraint_display_has_metadata_only() {
    let err = Error::Constraint(Box::new(ConstraintViolation {
        kind: ConstraintKind::Unique,
        constraint: Some("users_email_key".to_owned()),
        table: Some("users".to_owned()),
        column: Some("email".to_owned()),
        sqlstate: "23505".to_owned(),
    }));
    assert_eq!(
        err.to_string(),
        "unique constraint violation (users_email_key) on table users.email [SQLSTATE 23505]"
    );
    assert!(err.is_unique_violation());
    assert!(!Error::PoolTimeout.is_unique_violation());
}

#[test]
fn kind_and_retryable() {
    assert_eq!(Error::Deadlock.kind(), ErrorKind::Deadlock);
    assert_eq!(
        Error::SerializationFailure.kind(),
        ErrorKind::SerializationFailure
    );
    assert!(Error::Deadlock.is_retryable());
    assert!(Error::SerializationFailure.is_retryable());
    assert!(Error::LockTimeout.is_retryable());
    assert!(Error::PoolTimeout.is_retryable());
    assert!(!Error::QueryTimeout.is_retryable());
    // Unknown outcome: distinguishable, not auto-retryable
    // (the cancelled statement's cause is unknown).
    let unknown = Error::UnknownOutcome {
        operation: "execute query".to_owned(),
    };
    assert_eq!(unknown.kind(), ErrorKind::UnknownOutcome);
    assert!(!unknown.is_retryable());
    assert!(unknown.to_string().contains("outcome is unknown"));
    assert!(!Error::invalid_query("x").is_retryable());
    // Conflict deliberately carries the caller-supplied pk.
    let conflict = Error::Conflict {
        table: "users".to_owned(),
        id: "42".to_owned(),
    };
    assert_eq!(conflict.kind(), ErrorKind::Conflict);
    assert!(conflict.to_string().contains("42"));
}

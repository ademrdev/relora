//! Transaction unit tests: options validation, aborted
//! classification, `Send` bounds.

use std::sync::Arc;
use std::time::Duration;

use relora_core::{ConstraintViolation, DatabaseError, Error};

use super::aborted::{AbortedError, AbortedState, record_aborted};
use super::options::{IsolationLevel, TxOptions};

use super::*;

#[test]
fn tx_options_validation_and_sql() {
    assert!(TxOptions::default().validate().is_ok());
    assert_eq!(TxOptions::default().set_transaction_sql(), None);

    let read_only = TxOptions::default().read_only();
    assert_eq!(
        read_only.set_transaction_sql().as_deref(),
        Some("SET TRANSACTION READ ONLY")
    );

    let serializable = TxOptions::default()
        .isolation(IsolationLevel::Serializable)
        .read_only()
        .deferrable();
    assert!(serializable.validate().is_ok());
    assert_eq!(
        serializable.set_transaction_sql().as_deref(),
        Some("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE READ ONLY DEFERRABLE")
    );

    let bad = TxOptions::default().deferrable();
    assert!(matches!(bad.validate(), Err(Error::InvalidConfig { .. })));

    // Per-transaction statement timeout: zero rejected (0
    // would disable it in Postgres), sub-ms accepted (rounds
    // up to 1ms when applied), absurd values rejected.
    assert!(
        TxOptions::default()
            .statement_timeout(Duration::from_millis(50))
            .validate()
            .is_ok()
    );
    assert!(
        TxOptions::default()
            .statement_timeout(Duration::from_micros(500))
            .validate()
            .is_ok()
    );
    for bad_timeout in [
        Duration::ZERO,
        Duration::from_millis(u64::from(i32::MAX.cast_unsigned()) + 1),
    ] {
        let bad = TxOptions::default().statement_timeout(bad_timeout);
        assert!(
            matches!(bad.validate(), Err(Error::InvalidConfig { .. })),
            "{bad_timeout:?}"
        );
    }
    // statement_timeout alone does not emit SET TRANSACTION.
    assert_eq!(
        TxOptions::default()
            .statement_timeout(Duration::from_secs(1))
            .set_transaction_sql(),
        None
    );
}

/// Compile-time misuse checks: commit consumes the transaction,
/// so use-after-commit and double-commit do not compile; the
/// transaction future is `Send`.
#[test]
fn transaction_is_send() {
    fn assert_send<T: Send>() {}
    assert_send::<Transaction>();
    assert_send::<crate::Database>();
}

/// Aborted-state classification: server statement errors
/// record (first wins, variant preserved for retry);
/// client-side errors record nothing.
#[test]
fn aborted_snapshot_classification() {
    for err in [
        Error::SerializationFailure,
        Error::Deadlock,
        Error::LockTimeout,
        Error::QueryTimeout,
        Error::Constraint(Box::new(ConstraintViolation {
            kind: relora_core::ConstraintKind::Unique,
            constraint: Some("users_email_key".to_owned()),
            table: Some("users".to_owned()),
            column: None,
            sqlstate: "23505".to_owned(),
        })),
    ] {
        let snapshot = AbortedError::from_error(&err).unwrap();
        assert_eq!(
            snapshot.into_error().kind(),
            err.kind(),
            "{err:?} must round-trip"
        );
    }
    for err in [
        Error::invalid_query("nope"),
        Error::invalid_config("nope"),
        Error::decode("id", "nope"),
        Error::Encode {
            message: "nope".to_owned(),
        },
        Error::NotFound {
            table: "users".to_owned(),
        },
        Error::MultipleRows {
            table: "users".to_owned(),
        },
        Error::PoolTimeout,
    ] {
        assert!(AbortedError::from_error(&err).is_none(), "{err:?}");
    }
    // First error wins: a later 25P02 must not mask a
    // retryable root cause.
    let state: AbortedState = Arc::new(std::sync::Mutex::new(None));
    record_aborted(&state, &Error::SerializationFailure);
    record_aborted(
        &state,
        &Error::Database(Box::new(DatabaseError {
            operation: "execute query".to_owned(),
            sqlstate: Some("25P02".to_owned()),
            constraint: None,
            table: None,
            column: None,
            source: None,
        })),
    );
    let snapshot = state.lock().unwrap().clone().unwrap();
    assert!(matches!(snapshot.into_error(), Error::SerializationFailure));
}

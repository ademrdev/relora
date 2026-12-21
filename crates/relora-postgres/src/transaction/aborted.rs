//! Aborted-transaction tracking: the first statement error
//! that put the transaction into Postgres' aborted state,
//! plus the in-flight guard that records an *unknown* abort
//! when a statement future is dropped mid-flight.

use std::future::Future;
use std::sync::Arc;

use relora_core::{ConstraintViolation, DatabaseError, Error};

/// Cloneable snapshot of the first statement error that
/// aborted the transaction (audit CRITICAL), or of an
/// in-flight statement whose outcome became unknown when
/// its future was dropped (audit HIGH).
///
/// Postgres puts a transaction into the aborted state on
/// *any* statement error: every later statement fails with
/// 25P02 and `COMMIT` silently becomes `ROLLBACK`. If the
/// caller catches the error and returns `Ok` from a
/// transaction closure, the old code committed (rolled
/// back) and reported success — work lost, retry defeated.
/// [`Transaction`](super::Transaction) therefore records
/// the first aborting error; `commit` then rolls back and
/// returns that error instead of `Ok`. The snapshot
/// preserves the typed variant (serialization failure and
/// deadlock stay retryable, constraint metadata is kept);
/// only the boxed driver source of [`Error::Database`] is
/// dropped, which `Display`/`Debug` never showed anyway.
///
/// The same silent rollback hid *caught cancellation*: a
/// statement future dropped mid-flight (client-side
/// timeout, `select!` losing branch) may still fail
/// server-side — statement timeout, lock timeout,
/// serialization failure — aborting the transaction after
/// the caller already caught the cancellation and returned
/// `Ok`. [`guarded`] therefore arms an in-flight guard on
/// first poll; dropping the future before completion
/// records [`AbortedError::Unknown`], so commit rolls back
/// and returns [`Error::UnknownOutcome`] instead of `Ok`.
/// That is deliberately conservative: the statement may in
/// fact have succeeded server-side, in which case the
/// rollback discards work that could have committed (a
/// false positive) — but the alternative, committing work
/// the caller believed cancelled or reporting success over
/// a silent rollback, is worse. Recover scoped work with
/// a savepoint: a statement cancelled *inside*
/// [`Transaction::savepoint`](super::Transaction::savepoint)
/// is rolled back to the savepoint and the outer
/// transaction stays usable.
///
/// Client-side errors do not abort a transaction and are
/// never recorded: encode/decode failures (the statement
/// never ran, or ran fine), invalid query/config, and
/// not-found/multiple-rows/conflict outcomes of statements
/// that succeeded.
#[derive(Debug, Clone)]
pub(crate) enum AbortedError {
    /// SQLSTATE 40001.
    SerializationFailure,
    /// SQLSTATE 40P01.
    Deadlock,
    /// SQLSTATE 55P03.
    LockTimeout,
    /// SQLSTATE 57014.
    QueryTimeout,
    /// Integrity constraint violation (class 23).
    Constraint(Box<ConstraintViolation>),
    /// Any other server/driver failure.
    Database {
        /// Operation label (never SQL or values).
        operation: String,
        /// SQLSTATE when reported.
        sqlstate: Option<String>,
        /// Constraint name when reported.
        constraint: Option<String>,
        /// Table name when reported.
        table: Option<String>,
        /// Column name when reported.
        column: Option<String>,
    },
    /// A statement/savepoint/stream producer was dropped
    /// mid-flight; its server-side outcome (and whether it
    /// aborted the transaction) is unknown. Upgradeable: a
    /// known aborting error drained from the connection
    /// afterwards replaces it (see [`record_aborted`]),
    /// preserving that error's retryability.
    Unknown {
        /// Operation label (never SQL or values).
        operation: String,
    },
}

impl AbortedError {
    /// Snapshots `err` when it is a statement error that
    /// aborts the transaction; `None` for client-side errors
    /// that leave the transaction usable.
    pub(super) fn from_error(err: &Error) -> Option<Self> {
        Some(match err {
            Error::SerializationFailure => Self::SerializationFailure,
            Error::Deadlock => Self::Deadlock,
            Error::LockTimeout => Self::LockTimeout,
            Error::QueryTimeout => Self::QueryTimeout,
            Error::Constraint(violation) => Self::Constraint(violation.clone()),
            Error::Database(details) => Self::Database {
                operation: details.operation.clone(),
                sqlstate: details.sqlstate.clone(),
                constraint: details.constraint.clone(),
                table: details.table.clone(),
                column: details.column.clone(),
            },
            Error::UnknownOutcome { operation } => Self::Unknown {
                operation: operation.clone(),
            },
            _ => return None,
        })
    }

    /// `true` for the unknown-outcome placeholder (the only
    /// snapshot a later known error may replace).
    pub(super) const fn is_unknown(&self) -> bool {
        matches!(self, Self::Unknown { .. })
    }

    /// Rebuilds the typed error for `commit` to return.
    pub(super) fn into_error(self) -> Error {
        match self {
            Self::SerializationFailure => Error::SerializationFailure,
            Self::Deadlock => Error::Deadlock,
            Self::LockTimeout => Error::LockTimeout,
            Self::QueryTimeout => Error::QueryTimeout,
            Self::Constraint(violation) => Error::Constraint(violation),
            Self::Database {
                operation,
                sqlstate,
                constraint,
                table,
                column,
            } => Error::Database(Box::new(DatabaseError {
                operation,
                sqlstate,
                constraint,
                table,
                column,
                source: None,
            })),
            Self::Unknown { operation } => Error::UnknownOutcome { operation },
        }
    }
}

/// Shared aborted-state handle: the transaction and any
/// streaming producer task record into the same slot. A
/// `std` mutex — never held across an await.
pub(crate) type AbortedState = Arc<std::sync::Mutex<Option<AbortedError>>>;

/// Records `err` as the transaction's aborting error when
/// it aborts. The *first known* error wins: later
/// statements only fail with 25P02 ("current transaction
/// is aborted"), which must not mask the root cause (or
/// its retryability).
///
/// The one replacement allowed is upgrading
/// [`AbortedError::Unknown`]: when a cancelled statement's
/// actual error is later drained from the connection —
/// surfaced by a subsequent statement, a stream drain, or
/// the rollback at commit — the known error replaces the
/// placeholder so a drained 40001/40P01 stays retryable.
/// A 25P02 never upgrades: it says only that *something*
/// aborted the transaction, which the placeholder already
/// says more honestly.
pub(crate) fn record_aborted(state: &AbortedState, err: &Error) {
    let Some(snapshot) = AbortedError::from_error(err) else {
        return;
    };
    if let AbortedError::Unknown { operation } = &snapshot {
        record_unknown(state, operation);
        return;
    }
    let mut slot = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match &*slot {
        None => *slot = Some(snapshot),
        Some(AbortedError::Unknown { .. }) if !is_in_failed_transaction(&snapshot) => {
            *slot = Some(snapshot);
        }
        Some(_) => {}
    }
}

/// `true` for SQLSTATE 25P02 (`in_failed_sql_transaction`):
/// the echo of an earlier abort, never the root cause.
fn is_in_failed_transaction(snapshot: &AbortedError) -> bool {
    matches!(
        snapshot,
        AbortedError::Database {
            sqlstate: Some(code),
            ..
        } if code == "25P02"
    )
}

/// Records an unknown abort for `operation` when nothing
/// is recorded yet. A known error (or an earlier unknown)
/// is never masked by a later cancellation.
pub(crate) fn record_unknown(state: &AbortedState, operation: &str) {
    let mut slot = state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if slot.is_none() {
        *slot = Some(AbortedError::Unknown {
            operation: operation.to_owned(),
        });
    }
}

/// In-flight guard: records [`AbortedError::Unknown`] on
/// drop unless disarmed. Created (armed) on the first
/// poll of the guarded future — see [`guarded`] — so a
/// future that was never polled records nothing, and a
/// future dropped while pending (caught timeout,
/// `select!` loss, task abort, panic) poisons the
/// transaction instead of letting commit guess.
struct InFlightGuard {
    state: AbortedState,
    operation: &'static str,
    armed: bool,
}

impl InFlightGuard {
    fn new(state: AbortedState, operation: &'static str) -> Self {
        Self {
            state,
            operation,
            armed: true,
        }
    }

    /// The guarded work completed (successfully or with an
    /// observed error, which the caller records itself):
    /// dropping the guard must record nothing.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if self.armed {
            record_unknown(&self.state, self.operation);
        }
    }
}

/// Runs `fut` under an in-flight guard for `operation`:
/// if this future is dropped (or panics) after its first
/// poll but before `fut` completes, an unknown abort is
/// recorded in `state`. Completion — `Ok` or observed
/// `Err` alike — disarms the guard; recording an observed
/// error stays the caller's job.
///
/// Arming on first poll rather than when the statement
/// reaches the server is deliberate: a future dropped
/// while still waiting for the transaction mutex never
/// sent anything, yet still records unknown (a documented
/// false positive; the transaction rolls back with
/// [`Error::UnknownOutcome`]). Distinguishing "not yet
/// sent" from "sent, outcome unknown" across every
/// executor/savepoint/stream path would need the guard
/// threaded through sqlx's own polling, and guessing
/// wrong in the other direction is the silent-rollback
/// bug this exists to prevent.
pub(crate) async fn guarded<T>(
    state: AbortedState,
    operation: &'static str,
    fut: impl Future<Output = T>,
) -> T {
    // Guard creation runs on first poll of this future:
    // a never-polled guarded future records nothing.
    let mut guard = InFlightGuard::new(state, operation);
    let output = fut.await;
    guard.disarm();
    output
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use super::*;

    fn new_state() -> AbortedState {
        Arc::new(std::sync::Mutex::new(None))
    }

    fn snapshot(state: &AbortedState) -> Option<AbortedError> {
        state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn database_error(sqlstate: &str) -> Error {
        Error::Database(Box::new(DatabaseError {
            operation: "execute query".to_owned(),
            sqlstate: Some(sqlstate.to_owned()),
            constraint: None,
            table: None,
            column: None,
            source: None,
        }))
    }

    /// Polls `fut` once (arming its guard) and drops it,
    /// simulating a caught timeout / `select!` loss.
    fn poll_once_and_drop<F: Future>(fut: F) {
        let mut fut = Box::pin(fut);
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));
        drop(fut);
    }

    #[tokio::test]
    async fn dropped_mid_flight_records_unknown() {
        let state = new_state();
        poll_once_and_drop(guarded(
            Arc::clone(&state),
            "execute query",
            std::future::pending::<()>(),
        ));
        let recorded = snapshot(&state).expect("unknown recorded");
        assert!(recorded.is_unknown(), "{recorded:?}");
        assert!(matches!(
            recorded.into_error(),
            Error::UnknownOutcome { .. }
        ));
    }

    #[tokio::test]
    async fn never_polled_records_nothing() {
        let state = new_state();
        drop(guarded(
            Arc::clone(&state),
            "execute query",
            std::future::pending::<()>(),
        ));
        assert!(snapshot(&state).is_none());
    }

    #[tokio::test]
    async fn completion_disarms_ok_and_err_alike() {
        let state = new_state();
        let value = guarded(Arc::clone(&state), "execute query", async { 7 }).await;
        assert_eq!(value, 7);
        let result: relora_core::Result<()> = guarded(Arc::clone(&state), "execute query", async {
            Err(Error::SerializationFailure)
        })
        .await;
        assert!(result.is_err());
        // Observed errors are the caller's to record; the
        // guard itself recorded nothing.
        assert!(snapshot(&state).is_none());
    }

    #[tokio::test]
    async fn panic_records_unknown() {
        let state = new_state();
        let guarded_state = Arc::clone(&state);
        let task = tokio::spawn(async move {
            guarded(guarded_state, "stream rows", async {
                panic!("producer exploded");
            })
            .await
        });
        assert!(task.await.unwrap_err().is_panic());
        assert!(snapshot(&state).is_some_and(|s| s.is_unknown()));
    }

    #[test]
    fn known_error_upgrades_unknown_but_25p02_does_not() {
        // Drained actual error replaces the placeholder,
        // preserving retryability.
        let state = new_state();
        record_unknown(&state, "execute query");
        record_aborted(&state, &Error::SerializationFailure);
        assert!(matches!(
            snapshot(&state),
            Some(AbortedError::SerializationFailure)
        ));
        // First known error wins afterwards.
        record_aborted(&state, &Error::Deadlock);
        assert!(matches!(
            snapshot(&state),
            Some(AbortedError::SerializationFailure)
        ));
        // A later cancellation never masks a known error.
        record_unknown(&state, "execute query");
        assert!(matches!(
            snapshot(&state),
            Some(AbortedError::SerializationFailure)
        ));

        // 25P02 is only the echo of the abort: the unknown
        // placeholder stays (it is the honester report).
        let state = new_state();
        record_unknown(&state, "execute query");
        record_aborted(&state, &database_error("25P02"));
        assert!(snapshot(&state).is_some_and(|s| s.is_unknown()));
        // But a drained non-25P02 database error upgrades.
        record_aborted(&state, &database_error("42P01"));
        assert!(matches!(
            snapshot(&state),
            Some(AbortedError::Database { .. })
        ));
    }

    #[test]
    fn client_side_errors_record_nothing() {
        let state = new_state();
        for err in [
            Error::invalid_query("nope"),
            Error::invalid_config("nope"),
            Error::decode("id", "type mismatch"),
            Error::Encode {
                message: "nope".to_owned(),
            },
            Error::NotFound {
                table: "users".to_owned(),
            },
        ] {
            record_aborted(&state, &err);
        }
        assert!(snapshot(&state).is_none());
    }

    #[tokio::test]
    async fn guarded_future_is_poll_driven() {
        // Sanity: guarded returns the inner output through
        // poll_fn exactly like awaiting it directly.
        let state = new_state();
        let mut fut = Box::pin(guarded(Arc::clone(&state), "execute query", async {
            poll_fn(|_| Poll::Ready(3)).await
        }));
        let value = poll_fn(|cx| Pin::new(&mut fut).poll(cx)).await;
        assert_eq!(value, 3);
        assert!(snapshot(&state).is_none());
    }
}

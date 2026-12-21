//! Bounded retry for serialization failures and deadlocks.
//!
//! Postgres requires the *whole transaction* to be retried after
//! SQLSTATE 40001 (serialization failure) or 40P01 (deadlock):
//! the transaction is aborted and no statement inside it can
//! succeed. [`Database::transaction_with_retry`] automates that
//! loop with bounded attempts and exponential backoff with
//! jitter. Only those two errors retry — deliberately narrower
//! than [`relora_core::Error::is_retryable`], which also covers
//! lock/pool timeouts that a blind whole-transaction retry does
//! not fix (and may worsen under contention).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use relora_core::{Error, Result};

use crate::database::Database;
use crate::transaction::{Transaction, TxOptions};

/// Maximum accepted [`RetryOptions::max_attempts`]. A hard bound
/// so a misconfiguration cannot retry (and hold pool connections)
/// effectively forever.
pub const MAX_RETRY_ATTEMPTS: u32 = 100;

/// Maximum accepted [`RetryOptions`] backoff
/// (`initial_backoff` / `max_backoff`). A hard bound so a
/// misconfiguration (e.g. `Duration::MAX`) cannot park a
/// retrying transaction in a backoff sleep effectively
/// forever; one minute between attempts is already far
/// beyond useful serialization-conflict backoff.
pub const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(60);

/// Retry policy for
/// [`Database::transaction_with_retry`].
///
/// Defaults: 5 attempts total (1 initial + 4 retries), backoff
/// starting at 10ms, doubling per failed attempt, capped at 1s,
/// with equal jitter applied to each sleep (half fixed, half
/// random) so concurrent transactions that collided do not retry
/// in lockstep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryOptions {
    /// Total attempts including the first. Must be
    /// `1..=MAX_RETRY_ATTEMPTS`; `1` disables retrying.
    pub max_attempts: u32,
    /// Backoff after the first failed attempt; doubles after
    /// each subsequent failure. Zero retries immediately.
    /// Must not exceed [`MAX_RETRY_BACKOFF`].
    pub initial_backoff: Duration,
    /// Upper bound for the (pre-jitter) backoff. Must be at
    /// least `initial_backoff` and at most
    /// [`MAX_RETRY_BACKOFF`].
    pub max_backoff: Duration,
}

impl Default for RetryOptions {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_secs(1),
        }
    }
}

impl RetryOptions {
    /// Sets the total attempt bound.
    #[must_use]
    pub const fn max_attempts(mut self, attempts: u32) -> Self {
        self.max_attempts = attempts;
        self
    }

    /// Sets the backoff after the first failed attempt.
    #[must_use]
    pub const fn initial_backoff(mut self, backoff: Duration) -> Self {
        self.initial_backoff = backoff;
        self
    }

    /// Sets the backoff cap.
    #[must_use]
    pub const fn max_backoff(mut self, backoff: Duration) -> Self {
        self.max_backoff = backoff;
        self
    }

    /// Validates the policy.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when `max_attempts` is
    /// outside `1..=MAX_RETRY_ATTEMPTS`, `max_backoff` is
    /// below `initial_backoff`, or either backoff exceeds
    /// [`MAX_RETRY_BACKOFF`].
    pub fn validate(&self) -> Result<()> {
        if self.max_attempts == 0 || self.max_attempts > MAX_RETRY_ATTEMPTS {
            return Err(Error::invalid_config(
                "retry max_attempts must be between 1 and 100",
            ));
        }
        if self.initial_backoff > MAX_RETRY_BACKOFF || self.max_backoff > MAX_RETRY_BACKOFF {
            return Err(Error::invalid_config(
                "retry backoff must not exceed 60 seconds",
            ));
        }
        if self.max_backoff < self.initial_backoff {
            return Err(Error::invalid_config(
                "retry max_backoff must be at least initial_backoff",
            ));
        }
        Ok(())
    }

    /// Pre-jitter backoff after failed attempt `attempt`
    /// (1-based): `initial_backoff * 2^(attempt-1)`, saturating
    /// and capped at `max_backoff`.
    #[must_use]
    pub fn backoff_after(&self, attempt: u32) -> Duration {
        if self.initial_backoff.is_zero() {
            return Duration::ZERO;
        }
        let mut scaled = self.initial_backoff;
        for _ in 0..attempt.saturating_sub(1) {
            if scaled >= self.max_backoff {
                break;
            }
            scaled = scaled.checked_mul(2).unwrap_or(Duration::MAX);
        }
        scaled.min(self.max_backoff)
    }
}

/// `true` only for the two errors a whole-transaction retry can
/// fix: serialization failure (40001) and deadlock (40P01).
const fn is_retryable_tx_error(err: &Error) -> bool {
    matches!(err, Error::SerializationFailure | Error::Deadlock)
}

/// SQLSTATE label for tracing; structural metadata only.
const fn sqlstate_label(err: &Error) -> &'static str {
    match err {
        Error::SerializationFailure => "40001",
        Error::Deadlock => "40P01",
        _ => "other",
    }
}

/// Equal jitter: half of `base` fixed plus a pseudo-random half,
/// so the result is in `[base/2, base]`. `seed` is injectable
/// for deterministic tests; production seeds from the clock.
/// This is decorrelation, not cryptography.
fn jittered(base: Duration, seed: u64) -> Duration {
    if base.is_zero() {
        return Duration::ZERO;
    }
    // xorshift64* — tiny, dependency-free, good enough to
    // decorrelate retry sleeps.
    let mut state = if seed == 0 {
        0x9E37_79B9_7F4A_7C15
    } else {
        seed
    };
    state ^= state >> 12;
    state ^= state << 25;
    state ^= state >> 27;
    let random = state.wrapping_mul(0x2545_F491_4F6C_DD1D);
    let half_nanos = base.as_nanos() / 2;
    let extra = if half_nanos == 0 {
        0
    } else {
        u128::from(random) % (half_nanos + 1)
    };
    // half + extra <= base, so this never exceeds the cap.
    Duration::from_nanos(u64::try_from(half_nanos + extra).unwrap_or(u64::MAX))
}

/// Clock-derived jitter seed, mixed with the attempt number so
/// successive retries of one transaction decorrelate too.
fn jitter_seed(attempt: u32) -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let mixed = u64::try_from(nanos & u128::from(u64::MAX)).unwrap_or(0);
    mixed ^ (u64::from(attempt) << 32) ^ u64::from(std::process::id())
}

impl Database {
    /// Runs `f` in a transaction, retrying the *whole*
    /// transaction on serialization failure (SQLSTATE 40001) or
    /// deadlock (40P01) per `retry`. Equivalent to
    /// [`Database::transaction_with_retry`] with default
    /// [`TxOptions`].
    ///
    /// # Errors
    ///
    /// See [`Database::transaction_with_retry`].
    pub async fn transaction_retry<T, F>(&self, retry: RetryOptions, f: F) -> Result<T>
    where
        F: AsyncFnMut(&mut Transaction) -> Result<T>,
    {
        self.transaction_with_retry(TxOptions::default(), retry, f)
            .await
    }

    /// Runs `f` in a transaction (see
    /// [`Database::transaction_with`]), retrying the *whole*
    /// transaction when an attempt fails with
    /// [`Error::SerializationFailure`] (40001) or
    /// [`Error::Deadlock`] (40P01) — whether the error surfaces
    /// from a statement inside the closure, from `COMMIT`
    /// itself, or was caught inside the closure (a caught
    /// statement error aborts the transaction, so commit
    /// returns it and the retry still triggers; see
    /// [`Database::transaction`]). A statement cancelled
    /// mid-flight and caught inside the closure surfaces as
    /// [`Error::UnknownOutcome`] and does *not* retry — its
    /// cause is unknown — unless the actual 40001/40P01 is
    /// drained from the connection, in which case that known
    /// error replaces it and retries as above. No other
    /// error retries: constraint violations,
    /// lock timeouts, pool timeouts, query timeouts, and errors
    /// the closure returns for other reasons propagate
    /// immediately. After `retry.max_attempts` attempts the last
    /// error propagates.
    ///
    /// # The closure must be re-runnable
    ///
    /// `f` is `AsyncFnMut` and may be called several times, each
    /// time with a fresh transaction. Therefore:
    ///
    /// - Re-read any state the decision depends on *inside* the
    ///   closure, on every attempt; values read before the call
    ///   (or captured from a previous attempt) may be stale —
    ///   that staleness is usually what caused the conflict.
    /// - Side effects outside the transaction (sending mail,
    ///   calling an API, mutating captured state) are **not**
    ///   rolled back between attempts. Keep them idempotent, or
    ///   defer them until this method returns `Ok`.
    /// - Captured handles that are cheap to clone (`Database`,
    ///   `Arc<_>`) should be cloned at the top of the closure so
    ///   each attempt's future owns its copies:
    ///
    /// ```no_run
    /// # async fn run(db: &relora_postgres::Database) -> relora_core::Result<()> {
    /// use relora_postgres::{IsolationLevel, RetryOptions, TxOptions};
    /// let options = TxOptions::default().isolation(IsolationLevel::Serializable);
    /// db.transaction_with_retry(options, RetryOptions::default(), async |tx| {
    ///     tx.raw_execute(
    ///         relora_core::AssertSqlSafe("UPDATE accounts SET balance = balance - $1"),
    ///         vec![relora_core::Value::I64(100)],
    ///     )
    ///     .await?;
    ///     Ok(())
    /// })
    /// .await
    /// # }
    /// ```
    ///
    /// # Cancellation
    ///
    /// Dropping/aborting this future stops retrying: during an
    /// attempt the transaction rolls back (see
    /// [`Database::transaction`]); during the backoff sleep no
    /// transaction is open and no further attempt starts. If
    /// cancellation races a `COMMIT` that already reached the
    /// server, the outcome is unknown — the transaction may have
    /// committed even though this future never returned.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] before any attempt for
    /// invalid `options`/`retry`; otherwise propagates the
    /// closure's or commit's error as described above.
    #[tracing::instrument(skip_all, fields(max_attempts = retry.max_attempts))]
    pub async fn transaction_with_retry<T, F>(
        &self,
        options: TxOptions,
        retry: RetryOptions,
        mut f: F,
    ) -> Result<T>
    where
        F: AsyncFnMut(&mut Transaction) -> Result<T>,
    {
        retry.validate()?;
        options.validate()?;
        let mut attempt: u32 = 1;
        loop {
            match self.transaction_with(options, &mut f).await {
                Ok(value) => {
                    if attempt > 1 {
                        tracing::debug!(attempt, "transaction succeeded after retry");
                    }
                    return Ok(value);
                }
                Err(err) => {
                    if !is_retryable_tx_error(&err) || attempt >= retry.max_attempts {
                        return Err(err);
                    }
                    let backoff = jittered(retry.backoff_after(attempt), jitter_seed(attempt));
                    tracing::warn!(
                        attempt,
                        max_attempts = retry.max_attempts,
                        sqlstate = sqlstate_label(&err),
                        backoff_ms = u64::try_from(backoff.as_millis()).unwrap_or(u64::MAX),
                        "transaction aborted by Postgres; retrying whole transaction"
                    );
                    if !backoff.is_zero() {
                        tokio::time::sleep(backoff).await;
                    }
                    attempt += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_validation() {
        let retry = RetryOptions::default();
        assert_eq!(retry.max_attempts, 5);
        assert!(retry.validate().is_ok());
        assert!(RetryOptions::default().max_attempts(1).validate().is_ok());
        assert!(
            RetryOptions::default()
                .max_attempts(MAX_RETRY_ATTEMPTS)
                .validate()
                .is_ok()
        );
        for bad in [
            RetryOptions::default().max_attempts(0),
            RetryOptions::default().max_attempts(MAX_RETRY_ATTEMPTS + 1),
            RetryOptions {
                initial_backoff: Duration::from_secs(2),
                max_backoff: Duration::from_secs(1),
                ..RetryOptions::default()
            },
            // Backoff upper bound (audit LOW).
            RetryOptions {
                initial_backoff: MAX_RETRY_BACKOFF + Duration::from_millis(1),
                max_backoff: MAX_RETRY_BACKOFF + Duration::from_millis(1),
                ..RetryOptions::default()
            },
            RetryOptions {
                max_backoff: Duration::MAX,
                ..RetryOptions::default()
            },
        ] {
            assert!(
                matches!(bad.validate(), Err(Error::InvalidConfig { .. })),
                "{bad:?}"
            );
        }
        // The backoff cap itself is valid.
        assert!(
            RetryOptions {
                initial_backoff: MAX_RETRY_BACKOFF,
                max_backoff: MAX_RETRY_BACKOFF,
                ..RetryOptions::default()
            }
            .validate()
            .is_ok()
        );
        // Zero backoff is valid (immediate retry).
        let zero = RetryOptions {
            initial_backoff: Duration::ZERO,
            max_backoff: Duration::ZERO,
            ..RetryOptions::default()
        };
        assert!(zero.validate().is_ok());
        assert_eq!(zero.backoff_after(3), Duration::ZERO);
    }

    #[test]
    fn backoff_doubles_and_caps() {
        let retry = RetryOptions {
            max_attempts: 10,
            initial_backoff: Duration::from_millis(10),
            max_backoff: Duration::from_millis(100),
        };
        assert_eq!(retry.backoff_after(1), Duration::from_millis(10));
        assert_eq!(retry.backoff_after(2), Duration::from_millis(20));
        assert_eq!(retry.backoff_after(3), Duration::from_millis(40));
        assert_eq!(retry.backoff_after(4), Duration::from_millis(80));
        assert_eq!(retry.backoff_after(5), Duration::from_millis(100));
        assert_eq!(retry.backoff_after(50), Duration::from_millis(100));
        // Saturates instead of overflowing on absurd inputs
        // (`validate` rejects these, but the pure function
        // must not overflow if called directly).
        let huge = RetryOptions {
            max_attempts: 100,
            initial_backoff: Duration::from_secs(60),
            max_backoff: Duration::MAX,
        };
        assert_eq!(huge.backoff_after(100), Duration::MAX);
    }

    #[test]
    fn jitter_stays_within_half_to_full() {
        let base = Duration::from_millis(100);
        for seed in 0..256u64 {
            let jittered = jittered(base, seed.wrapping_mul(0x9E37_79B9));
            assert!(jittered >= Duration::from_millis(50), "{jittered:?}");
            assert!(jittered <= base, "{jittered:?}");
        }
        assert_eq!(jittered(Duration::ZERO, 42), Duration::ZERO);
        // Sub-nanosecond-half bases do not panic or exceed base.
        assert!(jittered(Duration::from_nanos(1), 7) <= Duration::from_nanos(1));
    }

    #[test]
    fn only_serialization_and_deadlock_retry() {
        assert!(is_retryable_tx_error(&Error::SerializationFailure));
        assert!(is_retryable_tx_error(&Error::Deadlock));
        // Deliberately narrower than Error::is_retryable().
        for err in [
            Error::LockTimeout,
            Error::PoolTimeout,
            Error::QueryTimeout,
            Error::invalid_query("nope"),
            Error::invalid_config("nope"),
        ] {
            assert!(!is_retryable_tx_error(&err), "{err:?}");
        }
        assert_eq!(sqlstate_label(&Error::SerializationFailure), "40001");
        assert_eq!(sqlstate_label(&Error::Deadlock), "40P01");
    }
}

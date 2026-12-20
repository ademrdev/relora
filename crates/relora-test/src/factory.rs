//! Factories: build valid `NewX` values from a sequence number and
//! insert them, so tests state only what they care about.
//!
//! Implement [`Factory`] for a model once, near the model or in a
//! test-support module, then use [`Factory::create`] /
//! [`Factory::create_many`] in tests. Use [`unique_suffix`] (or
//! [`unique_email`]) inside `build` for unique columns: the suffix
//! mixes the sequence number with process/time randomness, so
//! parallel tests and repeated runs do not collide on unique
//! indexes even when they reuse the same sequence numbers.

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use relora_core::{ActiveRecord, Executor, Result};

/// Builds insert values for a model from a sequence number.
///
/// `seq` is caller-chosen (often from a [`Sequence`]); `build`
/// should be deterministic in `seq` apart from
/// [`unique_suffix`]-style uniqueness helpers.
pub trait Factory: ActiveRecord {
    /// Builds the `NewX` insert value for sequence number `seq`.
    fn build(seq: u64) -> Self::New;

    /// Builds and inserts one row, returning the stored model.
    ///
    /// # Errors
    ///
    /// Returns the database error from the insert, e.g. a unique
    /// violation when `build` does not vary a unique column.
    fn create<'a, E: Executor>(
        executor: &'a E,
        seq: u64,
    ) -> impl Future<Output = Result<Self>> + Send + 'a
    where
        Self: 'a,
        Self::New: Send + 'a,
    {
        Self::insert(executor, Self::build(seq))
    }

    /// Builds and inserts `count` rows with sequence numbers
    /// `seq_start..seq_start + count`, in order. Inserts are
    /// individual statements; wrap in a transaction for
    /// all-or-nothing semantics.
    ///
    /// # Errors
    ///
    /// Returns the first insert error; earlier rows stay inserted
    /// unless the executor is a transaction.
    fn create_many<'a, E: Executor>(
        executor: &'a E,
        seq_start: u64,
        count: u64,
    ) -> impl Future<Output = Result<Vec<Self>>> + Send + 'a
    where
        Self: 'a,
        Self::New: Send + 'a,
    {
        async move {
            let mut rows = Vec::new();
            for offset in 0..count {
                rows.push(Self::create(executor, seq_start.wrapping_add(offset)).await?);
            }
            Ok(rows)
        }
    }
}

/// A process-wide monotonic sequence for factory calls.
///
/// Share one per test module (or use [`Sequence::global`]) so each
/// factory build gets a fresh `seq` without bookkeeping.
///
/// ```
/// use relora_test::Sequence;
///
/// let seq = Sequence::new();
/// assert_eq!(seq.next(), 1);
/// assert_eq!(seq.next(), 2);
/// ```
#[derive(Debug, Default)]
pub struct Sequence {
    next: AtomicU64,
}

impl Sequence {
    /// A sequence whose first [`next`](Sequence::next) returns 1.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
        }
    }

    /// The shared process-wide sequence.
    #[must_use]
    pub fn global() -> &'static Self {
        static GLOBAL: Sequence = Sequence::new();
        &GLOBAL
    }

    /// Returns the next sequence number. Thread-safe; numbers are
    /// never repeated within the process (until `u64` wraparound).
    pub fn next(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }
}

/// A suffix unique across calls, processes, and runs, derived from
/// `seq` plus randomness: `"<seq>_<16 hex digits>"`.
///
/// Use it for unique columns in [`Factory::build`]:
/// `format!("user-{}@example.com", unique_suffix(seq))`, or just
/// [`unique_email`]. It is not a security token; the mixing is a
/// fast integer hash of time, pid, a call counter, and `seq`.
#[must_use]
pub fn unique_suffix(seq: u64) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX)
        });
    let mut state = seq
        ^ nanos.rotate_left(17)
        ^ u64::from(std::process::id()).rotate_left(41)
        ^ counter.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    // splitmix64 finalizer: bijective, so distinct inputs (the
    // counter alone guarantees that per process) stay distinct.
    state = (state ^ (state >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    state = (state ^ (state >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    state ^= state >> 31;
    format!("{seq}_{state:016x}")
}

/// A unique email address for sequence number `seq`, e.g.
/// `"user-3_9f2c…@example.com"`. See [`unique_suffix`].
#[must_use]
pub fn unique_email(seq: u64) -> String {
    format!("user-{}@example.com", unique_suffix(seq))
}

/// A unique `"<prefix>-<suffix>"` label for sequence number `seq`.
/// See [`unique_suffix`].
#[must_use]
pub fn unique_name(prefix: &str, seq: u64) -> String {
    format!("{prefix}-{}", unique_suffix(seq))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn unique_suffix_never_repeats_for_same_seq() {
        let suffixes: HashSet<String> = (0..1_000).map(|_| unique_suffix(7)).collect();
        assert_eq!(suffixes.len(), 1_000);
        assert!(unique_suffix(7).starts_with("7_"));
    }

    #[test]
    fn unique_helpers_shape() {
        assert!(unique_email(1).ends_with("@example.com"));
        assert!(unique_name("tag", 2).starts_with("tag-2_"));
    }

    #[test]
    fn sequence_is_monotonic() {
        let seq = Sequence::new();
        assert_eq!((seq.next(), seq.next(), seq.next()), (1, 2, 3));
    }
}

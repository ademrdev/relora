//! [`DatabaseOptions`] pool and pragma configuration.

use std::time::Duration;

use relora_core::{Error, Result};

/// Pool configuration for [`crate::Database::connect_with`].
///
/// `foreign_keys = ON` and `case_sensitive_like = ON` are always
/// applied and are not options: Relora's semantics (referential
/// integrity, Postgres-like `LIKE`) depend on them.
#[derive(Debug, Clone)]
pub struct DatabaseOptions {
    /// Maximum pooled connections. Default 5. SQLite allows one
    /// writer at a time; with WAL, readers proceed concurrently.
    /// A larger pool mainly helps read-heavy workloads.
    pub max_connections: u32,
    /// Minimum idle connections kept open. Default 0 (1 for
    /// in-memory databases, where the last connection closing
    /// would drop the database).
    pub min_connections: u32,
    /// How long to wait for a pooled connection before
    /// [`Error::PoolTimeout`]. Default 30s. Must be positive
    /// and at most 24 hours (see [`DatabaseOptions::validate`]).
    pub acquire_timeout: Duration,
    /// Close connections idle longer than this. Default 10
    /// minutes; `None` disables. Ignored for in-memory
    /// databases (the pinned connection must stay open). When
    /// set, must be positive and at most 24 hours.
    pub idle_timeout: Option<Duration>,
    /// Close connections older than this. Default 30 minutes;
    /// `None` disables. When set, must be positive and at
    /// most 24 hours.
    pub max_lifetime: Option<Duration>,
    /// How long to wait on a locked database before
    /// [`Error::LockTimeout`]: SQLite's busy handler for
    /// file databases, and Relora's bounded retry
    /// deadline for shared-cache in-memory
    /// `SQLITE_LOCKED` contention, which the busy
    /// handler does not cover (audit11 M1). Default 5s.
    /// Zero means fail immediately on contention; at
    /// most 24 hours.
    pub busy_timeout: Duration,
    /// Enable WAL journal mode for file databases. Default
    /// `true`: concurrent readers plus one writer, and the
    /// mode Relora's locking story assumes. The configured
    /// mode is enforced on connect and restored by the pool
    /// reset: `false` switches an existing WAL database back
    /// to DELETE journaling, and a raw-SQL `journal_mode`
    /// change never sticks across checkouts. Ignored for
    /// in-memory and read-only/immutable databases.
    pub wal: bool,
    /// Create the database file if it does not exist. Default
    /// `true` (unlike sqlx's default, so `sqlite:app.db` just
    /// works for a new app). Set `false` to fail on a missing
    /// file instead of silently creating an empty database at
    /// a mistyped path. A URL `mode=` parameter governs
    /// creation instead when present (see
    /// [`crate::Database::connect`]); `false` here contradicting
    /// `mode=rwc` is an error.
    pub create_if_missing: bool,
    /// Open the database read-only. Default `false`. A missing
    /// file is an error (creation never applies read-only). A
    /// URL `mode=ro` opens read-only regardless of this
    /// default; `true` here contradicting `mode=rw`/`rwc`/
    /// `memory` is an error.
    pub read_only: bool,
}

impl Default for DatabaseOptions {
    fn default() -> Self {
        Self {
            max_connections: 5,
            min_connections: 0,
            acquire_timeout: Duration::from_secs(30),
            idle_timeout: Some(Duration::from_mins(10)),
            max_lifetime: Some(Duration::from_mins(30)),
            busy_timeout: Duration::from_secs(5),
            wal: true,
            create_if_missing: true,
            read_only: false,
        }
    }
}

/// Upper bound for every timeout option: 24 hours. Beyond
/// that a timeout is indistinguishable from a hang, and
/// unbounded durations overflow the millisecond conversions
/// SQLite and sqlx apply internally — reject them as
/// configuration errors instead of wrapping or saturating.
pub(crate) const MAX_TIMEOUT: Duration = Duration::from_hours(24);

impl DatabaseOptions {
    /// Validates option combinations before connecting.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] for out-of-range values:
    /// zero `max_connections`, `min_connections` above it, a
    /// zero `acquire_timeout`/`idle_timeout`/`max_lifetime`,
    /// or any timeout over 24 hours.
    pub fn validate(&self) -> Result<()> {
        if self.max_connections == 0 {
            return Err(Error::invalid_config("max_connections must be at least 1"));
        }
        if self.min_connections > self.max_connections {
            return Err(Error::invalid_config(
                "min_connections cannot exceed max_connections",
            ));
        }
        if self.acquire_timeout.is_zero() {
            return Err(Error::invalid_config("acquire_timeout must be positive"));
        }
        if self.idle_timeout.is_some_and(|timeout| timeout.is_zero()) {
            return Err(Error::invalid_config(
                "idle_timeout must be positive when set",
            ));
        }
        if self.max_lifetime.is_some_and(|timeout| timeout.is_zero()) {
            return Err(Error::invalid_config(
                "max_lifetime must be positive when set",
            ));
        }
        for (name, timeout) in [
            ("acquire_timeout", Some(self.acquire_timeout)),
            ("busy_timeout", Some(self.busy_timeout)),
            ("idle_timeout", self.idle_timeout),
            ("max_lifetime", self.max_lifetime),
        ] {
            if timeout.is_some_and(|timeout| timeout > MAX_TIMEOUT) {
                return Err(Error::invalid_config(format!(
                    "{name} must be at most 24 hours"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_validation() {
        assert!(DatabaseOptions::default().validate().is_ok());
        for bad in [
            DatabaseOptions {
                max_connections: 0,
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                min_connections: 99,
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                acquire_timeout: Duration::ZERO,
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                idle_timeout: Some(Duration::ZERO),
                ..DatabaseOptions::default()
            },
            // M5: unbounded timeouts are config errors, not
            // hangs or overflowed millisecond conversions.
            DatabaseOptions {
                acquire_timeout: Duration::MAX,
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                busy_timeout: Duration::from_hours(25),
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                idle_timeout: Some(Duration::MAX),
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                max_lifetime: Some(Duration::from_hours(24) + Duration::from_secs(1)),
                ..DatabaseOptions::default()
            },
        ] {
            assert!(
                matches!(bad.validate(), Err(Error::InvalidConfig { .. })),
                "{bad:?}"
            );
        }
        // Boundary values are accepted; busy_timeout zero is
        // the documented fail-immediately setting.
        assert!(
            DatabaseOptions {
                acquire_timeout: MAX_TIMEOUT,
                busy_timeout: Duration::ZERO,
                ..DatabaseOptions::default()
            }
            .validate()
            .is_ok()
        );
    }
}

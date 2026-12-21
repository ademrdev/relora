//! [`DatabaseOptions`] pool configuration and statement
//! timeout conversion.

use std::time::Duration;

use relora_core::{Error, Result};

/// Pool configuration for [`crate::Database::connect_with`].
#[derive(Debug, Clone)]
pub struct DatabaseOptions {
    /// Maximum pooled connections. Default 10.
    pub max_connections: u32,
    /// Minimum idle connections kept open. Default 0.
    pub min_connections: u32,
    /// How long to wait for a connection before
    /// [`Error::PoolTimeout`]. Default 30s. Must be positive
    /// and at most 24 hours.
    pub acquire_timeout: Duration,
    /// Close connections idle longer than this. Default 10 minutes;
    /// `None` disables. When set, positive and at most 24 hours.
    pub idle_timeout: Option<Duration>,
    /// Close connections older than this. Default 30 minutes;
    /// `None` disables. When set, positive and at most 24 hours.
    pub max_lifetime: Option<Duration>,
    /// Ping connections before handing them out. Default `true`.
    pub test_before_acquire: bool,
    /// Per-statement timeout applied to every pooled connection
    /// (Postgres `statement_timeout`). Default `None` (no
    /// timeout). Exceeding it yields [`Error::QueryTimeout`].
    /// Postgres takes whole milliseconds: the duration is
    /// rounded *up* to the next millisecond (so a sub-millisecond
    /// timeout becomes 1ms, never 0 — 0 would disable the
    /// timeout in Postgres). Zero is rejected. Only applied by
    /// [`crate::Database::connect_with`]; a pool passed to
    /// [`crate::Database::from_pool`] keeps its own settings.
    pub statement_timeout: Option<Duration>,
}

impl Default for DatabaseOptions {
    fn default() -> Self {
        Self {
            max_connections: 10,
            min_connections: 0,
            acquire_timeout: Duration::from_secs(30),
            idle_timeout: Some(Duration::from_mins(10)),
            max_lifetime: Some(Duration::from_mins(30)),
            test_before_acquire: true,
            statement_timeout: None,
        }
    }
}

impl DatabaseOptions {
    /// Validates option combinations before connecting.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] for out-of-range values.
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
        // Pool timeouts are bounded at 24 hours: beyond that a
        // wait is indistinguishable from a hang, and unbounded
        // durations overflow internal conversions. (The
        // statement timeout has its own i32-millisecond bound
        // in `statement_timeout_ms`.)
        for (name, timeout) in [
            ("acquire_timeout", Some(self.acquire_timeout)),
            ("idle_timeout", self.idle_timeout),
            ("max_lifetime", self.max_lifetime),
        ] {
            if timeout.is_some_and(|timeout| timeout > Duration::from_hours(24)) {
                return Err(Error::invalid_config(format!(
                    "{name} must be at most 24 hours"
                )));
            }
        }
        if let Some(timeout) = self.statement_timeout {
            statement_timeout_ms(timeout)?;
        }
        Ok(())
    }
}

/// Converts a statement timeout to Postgres' whole milliseconds,
/// rounding up: any positive sub-millisecond duration becomes
/// 1ms. (Truncating would yield 0, which *disables*
/// `statement_timeout` in Postgres — the opposite of the
/// caller's intent.)
///
/// # Errors
///
/// Returns [`Error::InvalidConfig`] for zero or a duration whose
/// rounded-up milliseconds exceed `i32::MAX`.
pub(crate) fn statement_timeout_ms(timeout: Duration) -> Result<u32> {
    if timeout.is_zero() {
        return Err(Error::invalid_config(
            "statement_timeout must be positive (at least 1ms after rounding up); use None for no timeout",
        ));
    }
    let ceil_ms = timeout.as_millis() + u128::from(!timeout.as_nanos().is_multiple_of(1_000_000));
    u32::try_from(ceil_ms)
        .ok()
        .filter(|ms| *ms <= i32::MAX.cast_unsigned())
        .ok_or_else(|| {
            Error::invalid_config(
                "statement_timeout must be positive and at most i32::MAX milliseconds",
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_validation() {
        assert!(DatabaseOptions::default().validate().is_ok());
        let bad = DatabaseOptions {
            max_connections: 0,
            ..DatabaseOptions::default()
        };
        assert!(matches!(bad.validate(), Err(Error::InvalidConfig { .. })));
        let bad = DatabaseOptions {
            min_connections: 20,
            ..DatabaseOptions::default()
        };
        assert!(bad.validate().is_err());
        let bad = DatabaseOptions {
            acquire_timeout: Duration::ZERO,
            ..DatabaseOptions::default()
        };
        assert!(bad.validate().is_err());
        for bad in [
            DatabaseOptions {
                idle_timeout: Some(Duration::ZERO),
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                max_lifetime: Some(Duration::ZERO),
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                statement_timeout: Some(Duration::ZERO),
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                statement_timeout: Some(Duration::from_millis(
                    u64::from(i32::MAX.cast_unsigned()) + 1,
                )),
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                acquire_timeout: Duration::MAX,
                ..DatabaseOptions::default()
            },
            DatabaseOptions {
                idle_timeout: Some(Duration::from_hours(25)),
                ..DatabaseOptions::default()
            },
        ] {
            assert!(bad.validate().is_err(), "{bad:?}");
        }
        let good = DatabaseOptions {
            statement_timeout: Some(Duration::from_secs(5)),
            ..DatabaseOptions::default()
        };
        assert!(good.validate().is_ok());
    }

    #[test]
    fn statement_timeout_rounds_up_never_to_zero() {
        // Sub-millisecond must become 1ms, not 0 (0 disables
        // statement_timeout in Postgres).
        assert_eq!(statement_timeout_ms(Duration::from_micros(1)).unwrap(), 1);
        assert_eq!(statement_timeout_ms(Duration::from_micros(500)).unwrap(), 1);
        assert_eq!(statement_timeout_ms(Duration::from_micros(999)).unwrap(), 1);
        assert_eq!(statement_timeout_ms(Duration::from_millis(1)).unwrap(), 1);
        assert_eq!(
            statement_timeout_ms(Duration::from_micros(1_500)).unwrap(),
            2
        );
        assert_eq!(statement_timeout_ms(Duration::from_secs(5)).unwrap(), 5_000);
        assert!(statement_timeout_ms(Duration::ZERO).is_err());
        // Ceil can push the maximum over the i32 limit.
        let max = Duration::from_millis(u64::from(i32::MAX.cast_unsigned()));
        assert_eq!(statement_timeout_ms(max).unwrap(), i32::MAX.cast_unsigned());
        assert!(statement_timeout_ms(max + Duration::from_micros(1)).is_err());
        // A sub-ms option validates (it rounds up to 1ms).
        let sub_ms = DatabaseOptions {
            statement_timeout: Some(Duration::from_micros(500)),
            ..DatabaseOptions::default()
        };
        assert!(sub_ms.validate().is_ok());
    }
}

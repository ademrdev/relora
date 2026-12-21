//! [`IsolationLevel`] and [`TxOptions`]: how a transaction
//! begins.

use std::time::Duration;

use relora_core::{Error, Result};

use crate::database::statement_timeout_ms;

/// Transaction isolation level.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IsolationLevel {
    /// Postgres default: each statement sees a new snapshot.
    #[default]
    ReadCommitted,
    /// One snapshot for the whole transaction; serialization
    /// failures possible on write conflicts.
    RepeatableRead,
    /// Full serializability; be ready to retry on SQLSTATE 40001.
    Serializable,
}

impl IsolationLevel {
    /// SQL spelling for `SET TRANSACTION`.
    #[must_use]
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::ReadCommitted => "READ COMMITTED",
            Self::RepeatableRead => "REPEATABLE READ",
            Self::Serializable => "SERIALIZABLE",
        }
    }
}

/// Options for beginning a transaction.
#[derive(Debug, Clone, Copy, Default)]
pub struct TxOptions {
    /// Isolation level; `None` uses the server default.
    pub isolation: Option<IsolationLevel>,
    /// `READ ONLY` transaction.
    pub read_only: bool,
    /// `DEFERRABLE` (only valid with `SERIALIZABLE` + `READ ONLY`):
    /// waits for a safe snapshot with no serialization failures.
    pub deferrable: bool,
    /// Per-transaction statement timeout, applied with
    /// `SET LOCAL statement_timeout` right after `BEGIN`, so it
    /// overrides the pool-level
    /// [`DatabaseOptions::statement_timeout`](crate::DatabaseOptions::statement_timeout)
    /// for this transaction only and reverts at commit/rollback
    /// — it never leaks to the next user of the pooled
    /// connection. Exceeding it yields
    /// [`Error::QueryTimeout`] and aborts the transaction (use a
    /// savepoint if the caller wants to recover inside the same
    /// transaction). Postgres takes whole milliseconds: the
    /// duration rounds *up* (sub-millisecond becomes 1ms, never
    /// 0 — 0 would disable the timeout). Zero is rejected.
    /// `None` (default) keeps the pool/session setting.
    pub statement_timeout: Option<Duration>,
}

impl TxOptions {
    /// Sets the isolation level.
    #[must_use]
    pub const fn isolation(mut self, level: IsolationLevel) -> Self {
        self.isolation = Some(level);
        self
    }

    /// Marks the transaction read-only.
    #[must_use]
    pub const fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Marks the transaction deferrable (requires serializable +
    /// read-only).
    #[must_use]
    pub const fn deferrable(mut self) -> Self {
        self.deferrable = true;
        self
    }

    /// Sets the per-transaction statement timeout (`SET LOCAL`).
    /// See the [`TxOptions::statement_timeout`] field for
    /// rounding and scoping rules.
    #[must_use]
    pub const fn statement_timeout(mut self, timeout: Duration) -> Self {
        self.statement_timeout = Some(timeout);
        self
    }

    /// Validates option combinations.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] when `deferrable` is set
    /// without serializable read-only, or `statement_timeout` is
    /// zero / above Postgres' millisecond range.
    pub fn validate(&self) -> Result<()> {
        if self.deferrable
            && !(self.read_only && self.isolation == Some(IsolationLevel::Serializable))
        {
            return Err(Error::invalid_config(
                "deferrable transactions require SERIALIZABLE READ ONLY",
            ));
        }
        if let Some(timeout) = self.statement_timeout {
            statement_timeout_ms(timeout)?;
        }
        Ok(())
    }

    /// `SET TRANSACTION ...` statement, or `None` for defaults.
    /// Built only from enum labels and booleans — no user text.
    pub(super) fn set_transaction_sql(self) -> Option<String> {
        if self.isolation.is_none() && !self.read_only && !self.deferrable {
            return None;
        }
        let mut sql = String::from("SET TRANSACTION");
        if let Some(level) = self.isolation {
            sql.push_str(" ISOLATION LEVEL ");
            sql.push_str(level.as_sql());
        }
        if self.read_only {
            sql.push_str(" READ ONLY");
        }
        if self.deferrable {
            sql.push_str(" DEFERRABLE");
        }
        Some(sql)
    }
}

//! [`Database`]: the connection pool and entry point for queries
//! and transactions.

use std::str::FromStr as _;
use std::time::Duration;

use relora_core::{AssertSqlSafe, Error, Executor, Model, RawRow, Result, Sql, Value};
use sqlx::postgres::{PgConnectOptions, PgPool, PgPoolOptions};

use crate::error_map::map_error;
use crate::execute::{execute_on, fetch_models_on, fetch_rows_on, fetch_scalar_i64_on};
use crate::transaction::{Transaction, TxOptions};

/// Pool configuration for [`Database::connect_with`].
#[derive(Debug, Clone)]
pub struct DatabaseOptions {
    /// Maximum pooled connections. Default 10.
    pub max_connections: u32,
    /// Minimum idle connections kept open. Default 0.
    pub min_connections: u32,
    /// How long to wait for a connection before
    /// [`Error::PoolTimeout`]. Default 30s.
    pub acquire_timeout: Duration,
    /// Close connections idle longer than this. Default 10 minutes;
    /// `None` disables.
    pub idle_timeout: Option<Duration>,
    /// Close connections older than this. Default 30 minutes;
    /// `None` disables.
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
    /// [`Database::connect_with`]; a pool passed to
    /// [`Database::from_pool`] keeps its own settings.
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
fn statement_timeout_ms(timeout: Duration) -> Result<u32> {
    if timeout.is_zero() {
        return Err(Error::invalid_config(
            "statement_timeout must be positive (at least 1ms after rounding up);              use None for no timeout",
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

/// A Postgres database handle backed by a sqlx connection pool.
///
/// Clone is cheap (the pool is reference-counted). Implements
/// [`Executor`], so builder and Active Record calls take `&db`
/// exactly as they take `&tx` inside a transaction.
#[derive(Debug, Clone)]
pub struct Database {
    pool: PgPool,
}

impl Database {
    /// Connects with default pool options.
    ///
    /// `url` is a Postgres connection string
    /// (`postgres://user:pass@host:5432/dbname`). It is never
    /// logged or included in errors.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] for a malformed URL and
    /// [`Error::Database`] / [`Error::PoolTimeout`] when connecting
    /// fails.
    #[tracing::instrument(skip_all)]
    pub async fn connect(url: &str) -> Result<Self> {
        Self::connect_with(url, DatabaseOptions::default()).await
    }

    /// Connects with explicit pool options.
    ///
    /// # Errors
    ///
    /// See [`Database::connect`]; also [`Error::InvalidConfig`]
    /// for invalid options.
    #[tracing::instrument(skip_all, fields(max_connections = options.max_connections))]
    pub async fn connect_with(url: &str, options: DatabaseOptions) -> Result<Self> {
        options.validate()?;
        let mut connect_options = PgConnectOptions::from_str(url)
            .map_err(|_| Error::invalid_config("malformed Postgres connection string"))?;
        if let Some(timeout) = options.statement_timeout {
            // Validated above; ceil to whole ms so sub-ms never
            // becomes 0 (which disables the timeout in Postgres).
            let ms = statement_timeout_ms(timeout)?;
            connect_options = connect_options.options([("statement_timeout", ms.to_string())]);
        }
        let pool = PgPoolOptions::new()
            .max_connections(options.max_connections)
            .min_connections(options.min_connections)
            .acquire_timeout(options.acquire_timeout)
            .idle_timeout(options.idle_timeout)
            .max_lifetime(options.max_lifetime)
            .test_before_acquire(options.test_before_acquire)
            .connect_with(connect_options)
            .await
            .map_err(|err| map_error("connect to database", err))?;
        tracing::info!("connected to database");
        Ok(Self { pool })
    }

    /// Wraps an existing sqlx pool (bring your own pool).
    #[must_use]
    pub fn from_pool(pool: PgPool) -> Self {
        Self { pool }
    }

    /// The underlying sqlx pool, for interop (migrations, listeners,
    /// sqlx-native queries).
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Closes the pool, waiting for in-flight queries to finish.
    pub async fn close(&self) {
        self.pool.close().await;
    }

    /// Returns `true` after [`Database::close`].
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.pool.is_closed()
    }

    /// Begins a transaction with default options. Prefer the
    /// closure form [`Database::transaction`], which commits or
    /// rolls back automatically; a manually begun transaction rolls
    /// back on drop if neither committed nor rolled back.
    ///
    /// # Errors
    ///
    /// Returns [`Error::PoolTimeout`] or [`Error::Database`] when
    /// no connection is available or `BEGIN` fails.
    pub async fn begin(&self) -> Result<Transaction> {
        self.begin_with(TxOptions::default()).await
    }

    /// Begins a transaction with isolation / read-only options.
    ///
    /// # Errors
    ///
    /// See [`Database::begin`]; also [`Error::InvalidConfig`] for
    /// invalid option combinations.
    #[tracing::instrument(skip_all)]
    pub async fn begin_with(&self, options: TxOptions) -> Result<Transaction> {
        options.validate()?;
        let tx = self
            .pool
            .begin()
            .await
            .map_err(|err| map_error("begin transaction", err))?;
        let mut transaction = Transaction::new(tx);
        transaction.apply_options(&options).await?;
        Ok(transaction)
    }

    /// Runs `f` in a transaction: commits when the closure returns
    /// `Ok`, rolls back when it returns `Err` (including via `?`
    /// early return).
    ///
    /// ```no_run
    /// # async fn run(db: &relora_postgres::Database) -> relora_core::Result<()> {
    /// let total = db
    ///     .transaction(async |tx| {
    ///         tx.raw_execute(
    ///             relora_core::AssertSqlSafe("UPDATE accounts SET balance = balance - $1"),
    ///             vec![relora_core::Value::I64(100)],
    ///         )
    ///         .await?;
    ///         Ok(100)
    ///     })
    ///     .await?;
    /// # let _ = total;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// # Errors
    ///
    /// Propagates the closure's error after rolling back, or a
    /// database error from begin/commit.
    pub async fn transaction<T, F>(&self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        self.transaction_with(TxOptions::default(), f).await
    }

    /// Like [`Database::transaction`] with isolation / read-only
    /// options.
    ///
    /// # Errors
    ///
    /// See [`Database::transaction`].
    #[tracing::instrument(skip_all)]
    pub async fn transaction_with<T, F>(&self, options: TxOptions, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Transaction) -> Result<T>,
    {
        let mut tx = self.begin_with(options).await?;
        match f(&mut tx).await {
            Ok(value) => {
                tx.commit().await?;
                Ok(value)
            }
            Err(err) => {
                if let Err(rollback_err) = tx.rollback().await {
                    tracing::warn!(
                        error = %rollback_err,
                        "transaction rollback failed; propagating original error"
                    );
                }
                Err(err)
            }
        }
    }

    /// Raw SQL escape hatch: executes asserted-safe SQL with bound
    /// parameters, returning rows affected.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error on failure.
    pub async fn raw_execute(&self, sql: AssertSqlSafe<'_>, params: Vec<Value>) -> Result<u64> {
        self.execute(sql.into(), params).await
    }

    /// Raw SQL escape hatch: fetches raw rows.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error, or [`Error::Decode`] for
    /// unsupported column types.
    pub async fn raw_fetch_rows(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Vec<RawRow>> {
        self.fetch_rows(sql.into(), params).await
    }

    /// Raw SQL escape hatch: fetches models. The query must select
    /// exactly `M`'s columns in metadata order.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error or [`Error::Decode`].
    pub async fn raw_fetch_models<M: Model>(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        self.fetch_models(sql.into(), params).await
    }

    /// Raw SQL escape hatch: fetches an `i64` scalar.
    ///
    /// # Errors
    ///
    /// Returns the mapped database error or [`Error::Decode`].
    pub async fn raw_fetch_scalar_i64(
        &self,
        sql: AssertSqlSafe<'_>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        self.fetch_scalar_i64(sql.into(), params).await
    }

    /// Acquires a pooled connection, mapping timeout to
    /// [`Error::PoolTimeout`].
    async fn acquire(&self) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        self.pool
            .acquire()
            .await
            .map_err(|err| map_error("acquire connection", err))
    }
}

impl Executor for Database {
    #[tracing::instrument(skip_all, fields(table = M::TABLE.name))]
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Vec<M>> {
        let mut conn = self.acquire().await?;
        fetch_models_on(&mut conn, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<u64> {
        let mut conn = self.acquire().await?;
        execute_on(&mut conn, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> Result<Option<i64>> {
        let mut conn = self.acquire().await?;
        fetch_scalar_i64_on(&mut conn, sql.as_str(), params).await
    }

    #[tracing::instrument(skip_all, fields(params = params.len()))]
    async fn fetch_rows<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> Result<Vec<RawRow>> {
        let mut conn = self.acquire().await?;
        fetch_rows_on(&mut conn, sql.as_str(), params).await
    }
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

    #[tokio::test]
    async fn malformed_url_is_invalid_config_without_echo() {
        let err = Database::connect("not a url with secret-password")
            .await
            .unwrap_err();
        assert!(matches!(err, Error::InvalidConfig { .. }));
        assert!(!err.to_string().contains("secret-password"));
    }
}

//! [`TestDbBuilder`]: configuration and setup entry points for
//! [`TestDb`](crate::TestDb).

use std::str::FromStr as _;

use relora_core::AssertSqlSafe;
use relora_migrate::Migrator;
use relora_postgres::Database;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};

use crate::error::{Error, Result};
use crate::test_db::{
    TestDb, check_guard, drop_schema, generate_schema_name, quote_validated, resolve_url,
    setup_error, validate_schema_name,
};

/// Builder for [`TestDb`]. Defaults: URL from
/// `RELORA_TEST_DATABASE_URL` only (never `DATABASE_URL`, which
/// may point at a real application database), safety guard on,
/// generated unique schema, 5 pooled connections.
#[derive(Clone)]
pub struct TestDbBuilder {
    url: Option<String>,
    allow_unsafe: bool,
    max_connections: u32,
    schema: Option<String>,
}

/// Manual `Debug`: the URL (which may contain a password) is
/// never printed, only whether one was set.
impl std::fmt::Debug for TestDbBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestDbBuilder")
            .field("url", &self.url.as_ref().map(|_| "<redacted>"))
            .field("allow_unsafe", &self.allow_unsafe)
            .field("max_connections", &self.max_connections)
            .field("schema", &self.schema)
            .finish()
    }
}

impl Default for TestDbBuilder {
    fn default() -> Self {
        Self {
            url: None,
            allow_unsafe: false,
            max_connections: 5,
            schema: None,
        }
    }
}

impl TestDbBuilder {
    /// A builder with defaults; see the type docs.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Uses `url` instead of the environment variables. The URL is
    /// never logged or included in errors.
    #[must_use]
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = Some(url.into());
        self
    }

    /// Explicitly overrides the non-test-database guard.
    ///
    /// Only call this when the target really is a disposable test
    /// database whose name has no `test` token (for
    /// example a throwaway CI service named `postgres`). Schema
    /// isolation still applies, but [`TestDb::truncate`] and
    /// [`TestDb::cleanup`] will run against that database.
    #[must_use]
    pub fn allow_unsafe(mut self) -> Self {
        self.allow_unsafe = true;
        self
    }

    /// Maximum pooled connections in the test schema pool.
    /// Default 5.
    #[must_use]
    pub fn max_connections(mut self, max_connections: u32) -> Self {
        self.max_connections = max_connections;
        self
    }

    /// Uses a fixed schema name instead of a generated unique one.
    /// The schema must not already exist (setup fails rather than
    /// reusing a schema with unknown contents) and must be a plain
    /// identifier. Prefer the generated name: fixed names collide
    /// under parallel tests.
    #[must_use]
    pub fn schema_name(mut self, schema: impl Into<String>) -> Self {
        self.schema = Some(schema.into());
        self
    }

    /// Creates the isolated schema and connects, without running
    /// migrations or DDL.
    ///
    /// # Errors
    ///
    /// [`Error::MissingDatabaseUrl`] when no URL is available,
    /// [`Error::UnsafeDatabase`] when the guard refuses the target,
    /// [`Error::InvalidConfig`] for a malformed URL/options, or a
    /// setup/database error when connecting or creating the schema
    /// fails.
    pub async fn setup(self) -> Result<TestDb> {
        self.connect().await
    }

    /// Like [`setup`](TestDbBuilder::setup), then runs `migrator`
    /// inside the isolated schema (the `_relora_migrations`
    /// tracking table lands in the schema too, so parallel tests
    /// never share migration state). On failure the schema is
    /// dropped before returning the error.
    ///
    /// # Errors
    ///
    /// See [`setup`](TestDbBuilder::setup); migration failures are
    /// [`Error::Migrate`].
    pub async fn setup_with_migrations(self, migrator: &Migrator) -> Result<TestDb> {
        let test_db = self.connect().await?;
        if let Err(err) = migrator.run(test_db.db.pool()).await {
            let _ = test_db.cleanup().await;
            return Err(Error::Migrate(err));
        }
        Ok(test_db)
    }

    /// Like [`setup`](TestDbBuilder::setup), then runs raw DDL
    /// statements (one statement per entry) inside the isolated
    /// schema. DDL is trusted test code, executed as written; on
    /// failure the schema is dropped before returning the error.
    ///
    /// # Errors
    ///
    /// See [`setup`](TestDbBuilder::setup).
    pub async fn setup_with_ddl(self, ddl: &[&str]) -> Result<TestDb> {
        let test_db = self.connect().await?;
        for statement in ddl {
            if let Err(err) = test_db
                .db
                .raw_execute(AssertSqlSafe(statement), Vec::new())
                .await
            {
                let _ = test_db.cleanup().await;
                return Err(Error::Core(err));
            }
        }
        Ok(test_db)
    }

    /// Guard, schema creation, and pool setup shared by all
    /// `setup*` entry points.
    async fn connect(self) -> Result<TestDb> {
        if self.max_connections == 0 {
            return Err(Error::InvalidConfig(
                "max_connections must be at least 1".to_owned(),
            ));
        }
        let url = resolve_url(self.url)?;
        let options = PgConnectOptions::from_str(&url)
            .map_err(|_| Error::InvalidConfig("malformed Postgres connection string".into()))?;
        check_guard(options.get_database(), self.allow_unsafe)?;
        let schema = match self.schema {
            Some(name) => validate_schema_name(&name)?,
            None => generate_schema_name(),
        };

        // Admin pool (default search_path) owns schema create/drop;
        // the test pool pins search_path to the schema.
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(options.clone())
            .await
            .map_err(|err| setup_error("connect to test database", err))?;
        let create = format!("CREATE SCHEMA {}", quote_validated(&schema));
        if let Err(err) = sqlx::query(sqlx::AssertSqlSafe(create.as_str()))
            .execute(&admin)
            .await
        {
            admin.close().await;
            return Err(setup_error("create test schema", err));
        }

        // Schema only — deliberately no `public` fallback: a
        // missing table must error, never silently resolve to a
        // same-named table in `public` (which truncate/cleanup
        // could then touch). `pg_catalog` is always implicitly
        // searched first by Postgres.
        //
        // Enforced per acquire, not just on connect: a session
        // that ran `SET search_path TO public`, `SET ROLE`, or
        // any other session-state change must not poison the
        // next checkout. `before_acquire` runs `DISCARD ALL`
        // (resets GUCs/role, drops temp tables, releases
        // advisory locks) and re-pins `search_path`; if that
        // fails (e.g. the connection was returned mid-transaction
        // by raw `BEGIN`), sqlx discards the connection and
        // opens a fresh one, which `after_connect` pins.
        let search_path = format!("SET search_path TO {}", quote_validated(&schema));
        let reset = format!("DISCARD ALL; {search_path}");
        let pool = PgPoolOptions::new()
            .max_connections(self.max_connections)
            .after_connect({
                let search_path = search_path.clone();
                move |conn, _meta| {
                    let search_path = search_path.clone();
                    Box::pin(async move {
                        sqlx::query(sqlx::AssertSqlSafe(search_path.as_str()))
                            .execute(conn)
                            .await?;
                        Ok(())
                    })
                }
            })
            .before_acquire(move |conn, _meta| {
                let reset = reset.clone();
                Box::pin(async move {
                    use sqlx::Connection as _;
                    use sqlx::Executor as _;
                    // DISCARD ALL deallocates prepared statements
                    // server-side; drop sqlx's cache first so it
                    // never reuses a dead statement name.
                    conn.clear_cached_statements().await?;
                    conn.execute(sqlx::AssertSqlSafe(reset.as_str())).await?;
                    Ok(true)
                })
            })
            .connect_with(options)
            .await;
        let pool = match pool {
            Ok(pool) => pool,
            Err(err) => {
                let _ = drop_schema(&admin, &schema).await;
                admin.close().await;
                return Err(setup_error("connect to test database", err));
            }
        };
        let test_db = TestDb {
            db: Database::from_pool(pool),
            admin,
            schema,
        };
        // Force one real connection so after_connect/search_path
        // failures surface here, not in the first test query.
        if let Err(err) = test_db
            .db
            .raw_execute(AssertSqlSafe("SELECT 1"), Vec::new())
            .await
        {
            let _ = test_db.cleanup().await;
            return Err(Error::Core(err));
        }
        Ok(test_db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_debug_never_prints_url() {
        let builder = TestDbBuilder::new()
            .url("postgres://user:secret-password@host/relora_test")
            .allow_unsafe();
        let debug = format!("{builder:?}");
        assert!(!debug.contains("secret-password"), "{debug}");
        assert!(!debug.contains("postgres://"), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }
}

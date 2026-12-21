//! [`TestDb`]: a real Postgres database isolated per test by a
//! unique schema, plus rollback and truncate isolation modes.
//!
//! Safety first: setup refuses to connect unless the database name
//! has a `test` token (a segment equal to `test`, starting with
//! `test_`, or ending with `_test`; so `latest_production` and
//! `contest` are refused) or the caller explicitly opts out with
//! [`TestDbBuilder::allow_unsafe`]. The check runs on the parsed
//! URL before any connection is opened, so pointing tests at
//! production by mistake fails fast and touches nothing. The URL
//! comes from the builder or `RELORA_TEST_DATABASE_URL` only —
//! `DATABASE_URL` is never consulted.

use relora_core::{Executor, Model, ModelStream, OwnedSql, RawRow, Sql, Value};
use relora_postgres::Database;
use sqlx::postgres::PgPool;

use crate::builder::TestDbBuilder;
use crate::error::{Error, Result};
use crate::recording::RecordingExecutor;

mod drop_schema;
mod guard;
mod rollback;

#[cfg(test)]
mod tests;

pub(crate) use drop_schema::{drop_schema, inheritance_closure, quote_validated, setup_error};
pub(crate) use guard::{check_guard, generate_schema_name, resolve_url, validate_schema_name};
pub use rollback::Rollback;

/// An isolated test database: a [`Database`] pool whose
/// connections all have `search_path` set to a unique schema
/// only (no `public` fallback, so same-named `public` tables are
/// invisible to unqualified references; created by setup, dropped
/// by [`cleanup`](TestDb::cleanup), which refuses when external
/// objects depend on the schema — see its docs for the exact
/// guarantee and its concurrent-DDL caveat). Session state is reset on
/// every pool acquire (`DISCARD ALL` plus re-pinning
/// `search_path`), so a `SET search_path`/`SET ROLE`/temp table
/// from one checkout cannot poison the next.
///
/// Implements [`Executor`] directly, so models, factories, and
/// builders take `&test_db` exactly as they take `&db` or `&tx`.
/// [`database`](TestDb::database) exposes the inner pool handle.
///
/// Always call [`cleanup`](TestDb::cleanup) when done — including
/// on test failure paths, e.g. by running the test body in a
/// closure and cleaning up before propagating its result. Dropping
/// without cleanup leaks the (uniquely named, `relora_test_…`)
/// schema; it never affects other tests.
pub struct TestDb {
    pub(crate) db: Database,
    pub(crate) admin: PgPool,
    pub(crate) schema: String,
}

/// Manual `Debug`: schema name only, never pool internals.
impl std::fmt::Debug for TestDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestDb")
            .field("schema", &self.schema)
            .finish_non_exhaustive()
    }
}

impl TestDb {
    /// Starts building a test database; see [`TestDbBuilder`].
    #[must_use]
    pub fn builder() -> TestDbBuilder {
        TestDbBuilder::new()
    }

    /// Setup from the environment with defaults: URL from
    /// `RELORA_TEST_DATABASE_URL` only, guard on, unique schema,
    /// no migrations.
    ///
    /// # Errors
    ///
    /// See [`TestDbBuilder::setup`].
    pub async fn setup() -> Result<Self> {
        Self::builder().setup().await
    }

    /// The inner [`Database`] (pool pinned to the test schema).
    #[must_use]
    pub fn database(&self) -> &Database {
        &self.db
    }

    /// The isolated schema name.
    #[must_use]
    pub fn schema(&self) -> &str {
        &self.schema
    }

    /// A [`RecordingExecutor`] over a clone of the inner database,
    /// for query-count assertions.
    #[must_use]
    pub fn recording(&self) -> RecordingExecutor<Database> {
        RecordingExecutor::new(self.db.clone())
    }

    /// Begins a rollback-mode transaction: everything done through
    /// the returned [`Rollback`] is discarded by
    /// [`Rollback::rollback`]. Fast isolation when the schema and
    /// seed data are shared; note DDL and sequence increments are
    /// not fully transactional in Postgres.
    ///
    /// # Errors
    ///
    /// Returns a database error when `BEGIN` fails.
    pub async fn begin_rollback(&self) -> Result<Rollback> {
        Ok(Rollback {
            tx: self.db.begin().await?,
        })
    }

    /// Runs `f` in a rollback-mode transaction and always rolls
    /// back, whether `f` returns `Ok` or `Err`.
    ///
    /// # Errors
    ///
    /// Propagates `f`'s error after rolling back; when `f`
    /// succeeds but the rollback itself fails, returns that
    /// rollback error.
    pub async fn with_rollback<T, F>(&self, f: F) -> Result<T>
    where
        F: AsyncFnOnce(&mut Rollback) -> Result<T>,
    {
        let mut rollback = self.begin_rollback().await?;
        match f(&mut rollback).await {
            Ok(value) => {
                rollback.rollback().await?;
                Ok(value)
            }
            Err(err) => {
                let _ = rollback.rollback().await;
                Err(err)
            }
        }
    }

    /// Truncate-mode isolation: `TRUNCATE TABLE … RESTART
    /// IDENTITY` for the given tables (plain identifiers, always
    /// qualified with the isolated schema so a same-named table
    /// elsewhere is never the target). The setup-time safety
    /// guard is what makes this safe: a `TestDb` only exists for
    /// a test-named database or an explicit
    /// [`allow_unsafe`](TestDbBuilder::allow_unsafe) override.
    ///
    /// Deliberately no `CASCADE`: cascading would also truncate
    /// tables outside the isolated schema that hold foreign keys
    /// to these tables. When other tables reference the listed
    /// ones, Postgres refuses; list every referencing table
    /// explicitly (in one call) to truncate them together.
    ///
    /// Partition/inheritance trees are checked explicitly,
    /// because `TRUNCATE` follows them without `CASCADE`:
    /// truncating an internal partition/child deletes rows
    /// visible through an external parent, and truncating an
    /// internal parent truncates external partitions/children.
    /// If any listed table's tree (ancestors and descendants via
    /// `pg_inherits`) contains a relation outside the schema,
    /// truncate refuses with
    /// [`Error::CrossSchemaInheritance`] and truncates nothing.
    /// The listed tables and their internal tree are locked
    /// `ACCESS EXCLUSIVE` and the check runs in the same
    /// transaction as the `TRUNCATE`, so a concurrent
    /// `ATTACH PARTITION` / inheritance-child creation / foreign
    /// key referencing them cannot slip between check and
    /// truncate (the lock wait is bounded by `lock_timeout`).
    ///
    /// # Errors
    ///
    /// [`Error::InvalidIdentifier`] for an empty list or a
    /// non-identifier table name,
    /// [`Error::CrossSchemaInheritance`] as above; otherwise a
    /// setup error wrapping the database error (including the
    /// foreign-key refusal above).
    pub async fn truncate(&self, tables: &[&str]) -> Result<()> {
        if tables.is_empty() {
            return Err(Error::InvalidIdentifier(
                "truncate requires at least one table".to_owned(),
            ));
        }
        let schema = quote_validated(&self.schema);
        let mut quoted = Vec::with_capacity(tables.len());
        for table in tables {
            let table = relora_core::sql::quote_ident(table)
                .map_err(|_| Error::InvalidIdentifier((*table).to_owned()))?;
            quoted.push(format!("{schema}.{table}"));
        }
        // One transaction: lock the listed tables and their
        // internal partition/inheritance tree, check the tree
        // does not cross the schema boundary, then truncate.
        // `self.schema` and `tables` are validated plain
        // identifiers ([A-Za-z_][A-Za-z0-9_]*), safe to embed as
        // string literals in the catalog queries.
        let mut tx = self
            .db
            .pool()
            .begin()
            .await
            .map_err(|err| setup_error("truncate test tables", err))?;
        sqlx::query(sqlx::AssertSqlSafe("SET LOCAL lock_timeout = '10s'"))
            .execute(&mut *tx)
            .await
            .map_err(|err| setup_error("truncate test tables", err))?;
        let lock_sql = format!(
            "DO $$ DECLARE r record; BEGIN \
             FOR r IN {closure} \
               SELECT c.relname FROM closure \
                 JOIN pg_class c ON c.oid = closure.oid \
                 JOIN pg_namespace n ON n.oid = c.relnamespace \
                 WHERE n.nspname = '{schema_name}' \
                   AND c.relkind IN ('r', 'v', 'f', 'p', 'm') \
                 ORDER BY c.oid \
             LOOP EXECUTE format('LOCK TABLE {schema}.%I IN ACCESS EXCLUSIVE MODE', r.relname); \
             END LOOP; END $$",
            closure = inheritance_closure(&self.schema, tables),
            schema_name = self.schema,
        );
        sqlx::query(sqlx::AssertSqlSafe(lock_sql.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(|err| setup_error("truncate test tables", err))?;
        let external_sql = format!(
            "{closure} \
             SELECT COUNT(*) FROM closure \
               JOIN pg_class c ON c.oid = closure.oid \
               JOIN pg_namespace n ON n.oid = c.relnamespace \
               WHERE n.nspname <> '{schema_name}'",
            closure = inheritance_closure(&self.schema, tables),
            schema_name = self.schema,
        );
        let external: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(external_sql.as_str()))
            .fetch_one(&mut *tx)
            .await
            .map_err(|err| setup_error("check partition/inheritance tree of test tables", err))?;
        if external > 0 {
            let _ = tx.rollback().await;
            return Err(Error::CrossSchemaInheritance {
                schema: self.schema.clone(),
                external_relations: external,
            });
        }
        let sql = format!("TRUNCATE TABLE {} RESTART IDENTITY", quoted.join(", "));
        sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .execute(&mut *tx)
            .await
            .map_err(|err| setup_error("truncate test tables", err))?;
        tx.commit()
            .await
            .map_err(|err| setup_error("truncate test tables", err))?;
        Ok(())
    }

    /// Drops the isolated schema and closes both pools. Cloned
    /// [`Database`] handles obtained earlier must not be used
    /// afterwards.
    ///
    /// If objects outside the schema depend on objects inside
    /// it (a `public` view or foreign key referencing a test
    /// table, a default using a test sequence, ...), or a
    /// partition/inheritance tree crosses the schema boundary
    /// (an internal partition/child of an external parent, or
    /// external partitions/children of an internal parent),
    /// cleanup refuses with [`Error::ExternalDependents`] and
    /// leaves everything untouched, rather than cascading the
    /// drop outside the test schema. Drop those dependents /
    /// detach those links first, then drop the schema named in
    /// the error.
    ///
    /// Guarantee and its limit: existing external dependents
    /// are always detected, and every lockable relation in the
    /// schema is locked `ACCESS EXCLUSIVE` before the check, so
    /// concurrent DDL that would newly reference a test
    /// *relation* (view, foreign key, partition attach,
    /// inheritance child) blocks until cleanup finishes and
    /// then fails because the schema is gone. Postgres offers
    /// no lock for sequences, types, functions, or other
    /// non-relation objects (`LOCK TABLE` rejects sequences,
    /// indexes, and composite types; advisory locks are
    /// cooperative and external DDL does not take them), so
    /// concurrent DDL in another schema that *newly* references
    /// an internal sequence/type/function in the window between
    /// the check and the drop could still be cascaded. Do not
    /// run DDL referencing the test schema concurrently with
    /// cleanup.
    ///
    /// # Errors
    ///
    /// [`Error::ExternalDependents`] as above; otherwise a setup
    /// error when dropping the schema fails.
    pub async fn cleanup(self) -> Result<()> {
        self.db.close().await;
        let result = drop_schema(&self.admin, &self.schema).await;
        self.admin.close().await;
        result
    }
}

impl Executor for TestDb {
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<M>> {
        self.db.fetch_models(sql, params).await
    }

    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> relora_core::Result<u64> {
        self.db.execute(sql, params).await
    }

    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Option<i64>> {
        self.db.fetch_scalar_i64(sql, params).await
    }

    async fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<RawRow>> {
        self.db.fetch_rows(sql, params).await
    }

    async fn fetch_values<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<Vec<Value>>> {
        self.db.fetch_values(sql, params).await
    }

    async fn fetch_rows_atomic<'a, V>(
        &'a self,
        statements: Vec<(OwnedSql, Vec<Value>)>,
        validate: V,
    ) -> relora_core::Result<Vec<Vec<RawRow>>>
    where
        V: FnOnce(&[Vec<RawRow>]) -> relora_core::Result<()> + Send + 'a,
    {
        self.db.fetch_rows_atomic(statements, validate).await
    }

    fn stream_models<M: Model + 'static>(
        &self,
        sql: OwnedSql,
        params: Vec<Value>,
    ) -> ModelStream<'_, M> {
        self.db.stream_models(sql, params)
    }
}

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

use std::sync::atomic::{AtomicU64, Ordering};

use relora_core::{Executor, Model, RawRow, Sql, SqlProvenance, Value};
use relora_postgres::{Database, Transaction};
use sqlx::postgres::PgPool;

use crate::builder::TestDbBuilder;
use crate::error::{Error, Result};
use crate::recording::RecordingExecutor;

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
}

/// A transaction that exists only to be rolled back; see
/// [`TestDb::begin_rollback`]. Implements [`Executor`], so test
/// code runs against `&rollback` unchanged (builder and Active
/// Record calls generate their SQL, which is accepted). There is
/// deliberately no commit path and no raw-SQL access: the inner
/// transaction is not exposed, and every executor method rejects
/// asserted raw SQL ([`SqlProvenance::Asserted`]) with
/// [`Error::InvalidQuery`](relora_core::Error::InvalidQuery) —
/// hand-written SQL could contain `COMMIT` and silently break
/// rollback isolation, so `AssertSqlSafe("COMMIT")` (or any other
/// raw statement) never reaches the connection. The same applies
/// through a `RecordingExecutor<Rollback>`, which delegates here.
/// Use the builder/Active Record APIs inside rollback mode; run
/// raw setup SQL on the [`TestDb`] itself, outside the rollback.
#[derive(Debug)]
pub struct Rollback {
    tx: Transaction,
}

impl Rollback {
    /// Rolls back, discarding everything done in the transaction.
    ///
    /// # Errors
    ///
    /// Returns the database error when rollback fails.
    pub async fn rollback(self) -> Result<()> {
        self.tx.rollback().await?;
        Ok(())
    }
}

/// Rejects asserted raw SQL inside rollback mode: it could carry
/// `COMMIT`/`ROLLBACK`/`BEGIN` and break the isolation this type
/// exists to guarantee. Only Relora-generated SQL runs here.
fn reject_asserted(sql: Sql<'_>) -> relora_core::Result<()> {
    if sql.provenance() == SqlProvenance::Asserted {
        return Err(relora_core::Error::invalid_query(
            "raw SQL is not allowed in rollback mode: asserted SQL could              contain COMMIT and break rollback isolation; use the builder              or Active Record APIs, or run raw SQL on the TestDb outside              the rollback",
        ));
    }
    Ok(())
}

impl Executor for Rollback {
    async fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<M>> {
        reject_asserted(sql)?;
        self.tx.fetch_models(sql, params).await
    }

    async fn execute<'a>(&'a self, sql: Sql<'a>, params: Vec<Value>) -> relora_core::Result<u64> {
        reject_asserted(sql)?;
        self.tx.execute(sql, params).await
    }

    async fn fetch_scalar_i64<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Option<i64>> {
        reject_asserted(sql)?;
        self.tx.fetch_scalar_i64(sql, params).await
    }

    async fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> relora_core::Result<Vec<RawRow>> {
        reject_asserted(sql)?;
        self.tx.fetch_rows(sql, params).await
    }
}

/// Resolves the URL: explicit builder value, then
/// `RELORA_TEST_DATABASE_URL`. `DATABASE_URL` is deliberately
/// never consulted — it may point at a real application database.
/// Empty or whitespace-only values count as unset.
pub(crate) fn resolve_url(explicit: Option<String>) -> Result<String> {
    let candidates = [explicit, std::env::var("RELORA_TEST_DATABASE_URL").ok()];
    candidates
        .into_iter()
        .flatten()
        .find(|url| !url.trim().is_empty())
        .ok_or(Error::MissingDatabaseUrl)
}

/// `true` when a database name has a `test` token: split on
/// non-alphanumeric/underscore boundaries, a segment must equal
/// `test`, start with `test_`, or end with `_test`
/// (case-insensitive). Substring matches like `latest`,
/// `contest`, or `testing` do not count. Only pure-ASCII
/// segments count: a segment containing non-ASCII characters
/// (e.g. `test_é`, `é_test`) never satisfies the guard, so
/// lookalike Unicode names cannot slip through.
pub(crate) fn has_test_token(name: &str) -> bool {
    name.to_ascii_lowercase()
        // Split on ASCII boundaries only: a non-ASCII character
        // stays inside its segment (making it non-ASCII, hence
        // ineligible) instead of acting as a separator that
        // could leave a bare `test_` segment behind.
        .split(|c: char| c.is_ascii() && !c.is_ascii_alphanumeric() && c != '_')
        .any(|segment| {
            segment.is_ascii()
                && (segment == "test" || segment.starts_with("test_") || segment.ends_with("_test"))
        })
}

/// The non-test-database guard. Pure and connection-free so it is
/// unit-testable and refuses before anything is touched.
pub(crate) fn check_guard(database: Option<&str>, allow_unsafe: bool) -> Result<()> {
    if allow_unsafe {
        return Ok(());
    }
    match database {
        Some(name) if has_test_token(name) => Ok(()),
        other => Err(Error::UnsafeDatabase {
            database: other.map(ToOwned::to_owned),
        }),
    }
}

/// Validates a caller-chosen schema name. Reserved names are
/// rejected case-insensitively: `PUBLIC`, `Pg_Catalog`, and
/// `PG_temp` are refused just like their lowercase forms, even
/// though quoted identifiers would technically be distinct —
/// nobody choosing `PUBLIC` for a test schema means a schema
/// distinct from `public`.
pub(crate) fn validate_schema_name(name: &str) -> Result<String> {
    let lower = name.to_ascii_lowercase();
    let reserved = matches!(
        lower.as_str(),
        "public" | "information_schema" | "pg_catalog"
    ) || lower.starts_with("pg_");
    if reserved || name.len() > 63 || relora_core::sql::quote_ident(name).is_err() {
        return Err(Error::InvalidIdentifier(name.to_owned()));
    }
    Ok(name.to_owned())
}

/// `relora_test_<pid>_<counter>_<random hex>`, always a valid
/// identifier within Postgres' 63-byte limit.
pub(crate) fn generate_schema_name() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!(
        "relora_test_{}_{}_{}",
        std::process::id(),
        counter,
        crate::factory::unique_suffix(counter)
            .split('_')
            .next_back()
            .unwrap_or("0")
    )
}

/// Quotes an already-validated identifier. Generated and validated
/// names only reach here, so quoting cannot fail; fall back to the
/// raw name rather than panicking if that invariant ever breaks.
pub(crate) fn quote_validated(name: &str) -> String {
    relora_core::sql::quote_ident(name).unwrap_or_else(|_| name.to_owned())
}

/// `WITH RECURSIVE` prefix computing the partition/inheritance
/// closure (ancestors and descendants via `pg_inherits`) of the
/// named tables in `schema`, as a `closure(oid)` CTE. `schema`
/// and `tables` must be validated plain identifiers; they are
/// embedded as string literals.
fn inheritance_closure(schema: &str, tables: &[&str]) -> String {
    let names = tables
        .iter()
        .map(|table| format!("'{table}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "WITH RECURSIVE seed AS ( \
           SELECT c.oid FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace \
             WHERE n.nspname = '{schema}' AND c.relname IN ({names})), \
         closure AS ( \
           SELECT oid FROM seed \
           UNION \
           SELECT CASE WHEN i.inhrelid = closure.oid \
                       THEN i.inhparent ELSE i.inhrelid END \
             FROM pg_inherits i \
             JOIN closure ON i.inhrelid = closure.oid \
                          OR i.inhparent = closure.oid) "
    )
}

/// Drops the isolated schema on the admin pool, refusing when
/// objects outside the schema depend on objects inside it or a
/// partition/inheritance tree crosses the schema boundary.
///
/// The check and the drop run in one transaction that first
/// locks every lockable relation in the schema `ACCESS
/// EXCLUSIVE`, so a concurrent `CREATE VIEW` / foreign key /
/// partition attach referencing a test table cannot slip
/// between the check and the `DROP SCHEMA … CASCADE`. The lock
/// wait is bounded by `lock_timeout`. Non-relation objects
/// (sequences, types, functions, ...) cannot be locked in
/// Postgres, so concurrent DDL newly referencing one of those
/// in the check-to-drop window remains a documented caveat of
/// [`TestDb::cleanup`], not a guarantee this function makes.
pub(crate) async fn drop_schema(admin: &PgPool, schema: &str) -> Result<()> {
    let mut tx = admin
        .begin()
        .await
        .map_err(|err| setup_error("drop test schema", err))?;
    let quoted = quote_validated(schema);
    // `schema` is a validated plain identifier, safe to embed.
    // Bound the lock wait; set local so it cannot leak.
    sqlx::query(sqlx::AssertSqlSafe("SET LOCAL lock_timeout = '10s'"))
        .execute(&mut *tx)
        .await
        .map_err(|err| setup_error("drop test schema", err))?;
    // Lock every relation kind Postgres allows LOCK TABLE on:
    // tables, views, foreign/partitioned tables, materialized
    // views (relkinds r/v/f/p/m), in oid order to avoid
    // deadlocks between concurrent cleanups. The remaining
    // relkinds cannot be locked at all — LOCK TABLE rejects
    // sequences (S), indexes (i/I), toast tables (t), and
    // composite types (c) with "cannot lock relation" — and
    // types/functions/operators have no lock either; advisory
    // locks would not help, as external DDL does not take them.
    // Existing references to those objects are still caught by
    // the pg_depend check below; only concurrent creation of a
    // new reference to a non-relation object can slip through
    // (documented on TestDb::cleanup).
    let lock_sql = format!(
        "DO $$ DECLARE r record; BEGIN \
         FOR r IN SELECT c.relname FROM pg_class c \
           JOIN pg_namespace n ON n.oid = c.relnamespace \
           WHERE n.nspname = '{schema}' AND c.relkind IN ('r', 'v', 'f', 'p', 'm') \
           ORDER BY c.oid \
         LOOP EXECUTE format('LOCK TABLE {quoted}.%I IN ACCESS EXCLUSIVE MODE', r.relname); \
         END LOOP; END $$"
    );
    sqlx::query(sqlx::AssertSqlSafe(lock_sql.as_str()))
        .execute(&mut *tx)
        .await
        .map_err(|err| setup_error("drop test schema", err))?;
    let dependents: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(EXTERNAL_DEPENDENTS_SQL))
        .bind(schema)
        .fetch_one(&mut *tx)
        .await
        .map_err(|err| setup_error("check external dependents of test schema", err))?;
    if dependents > 0 {
        // Roll back (releasing the locks) and refuse: nothing
        // inside or outside the schema has been touched.
        let _ = tx.rollback().await;
        return Err(Error::ExternalDependents {
            schema: schema.to_owned(),
            dependents,
        });
    }
    let sql = format!("DROP SCHEMA IF EXISTS {quoted} CASCADE");
    sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .execute(&mut *tx)
        .await
        .map_err(|err| setup_error("drop test schema", err))?;
    tx.commit()
        .await
        .map_err(|err| setup_error("drop test schema", err))?;
    Ok(())
}

/// Counts distinct objects *outside* the schema (`$1`) that
/// depend on objects inside it, via `pg_depend`, plus external
/// relations linked to internal ones by partition/inheritance
/// (`pg_inherits` — those links are not recorded in `pg_depend`
/// at all for a child of an external parent, and an external
/// partition of an internal parent is recorded only as an
/// internal dependency, so both directions are checked here
/// explicitly). Internal dependencies (`deptype = 'i'`: toast
/// tables, row/array types) are ignored, and each dependent's
/// owning schema is resolved through its catalog class (rewrite
/// rules via their view, constraints via their table/domain,
/// defaults via their table, ...). A dependent class this query
/// does not know how to resolve counts as external: refusing is
/// the safe default.
const EXTERNAL_DEPENDENTS_SQL: &str = "
WITH target AS (SELECT oid FROM pg_namespace WHERE nspname = $1),
internal AS (
  SELECT oid FROM pg_class WHERE relnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_type WHERE typnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_proc WHERE pronamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_operator WHERE oprnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_opclass WHERE opcnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_opfamily WHERE opfnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_collation WHERE collnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_conversion WHERE connamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_ts_config WHERE cfgnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_ts_dict WHERE dictnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_ts_parser WHERE prsnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM pg_ts_template WHERE tmplnamespace IN (SELECT oid FROM target)
  UNION SELECT oid FROM target
),
external AS (
  SELECT DISTINCT d.classid, d.objid
  FROM pg_depend d
  WHERE d.refobjid IN (SELECT oid FROM internal)
    AND d.deptype <> 'i'
    AND CASE d.classid
      WHEN 'pg_class'::regclass THEN (SELECT relnamespace FROM pg_class WHERE oid = d.objid)
      WHEN 'pg_type'::regclass THEN (SELECT typnamespace FROM pg_type WHERE oid = d.objid)
      WHEN 'pg_proc'::regclass THEN (SELECT pronamespace FROM pg_proc WHERE oid = d.objid)
      WHEN 'pg_operator'::regclass THEN (SELECT oprnamespace FROM pg_operator WHERE oid = d.objid)
      WHEN 'pg_opclass'::regclass THEN (SELECT opcnamespace FROM pg_opclass WHERE oid = d.objid)
      WHEN 'pg_opfamily'::regclass THEN (SELECT opfnamespace FROM pg_opfamily WHERE oid = d.objid)
      WHEN 'pg_collation'::regclass THEN (SELECT collnamespace FROM pg_collation WHERE oid = d.objid)
      WHEN 'pg_conversion'::regclass THEN (SELECT connamespace FROM pg_conversion WHERE oid = d.objid)
      WHEN 'pg_ts_config'::regclass THEN (SELECT cfgnamespace FROM pg_ts_config WHERE oid = d.objid)
      WHEN 'pg_ts_dict'::regclass THEN (SELECT dictnamespace FROM pg_ts_dict WHERE oid = d.objid)
      WHEN 'pg_ts_parser'::regclass THEN (SELECT prsnamespace FROM pg_ts_parser WHERE oid = d.objid)
      WHEN 'pg_ts_template'::regclass THEN (SELECT tmplnamespace FROM pg_ts_template WHERE oid = d.objid)
      WHEN 'pg_rewrite'::regclass THEN (SELECT c.relnamespace FROM pg_rewrite r JOIN pg_class c ON c.oid = r.ev_class WHERE r.oid = d.objid)
      WHEN 'pg_constraint'::regclass THEN (SELECT CASE WHEN con.conrelid <> 0 THEN c.relnamespace ELSE t.typnamespace END FROM pg_constraint con LEFT JOIN pg_class c ON c.oid = con.conrelid LEFT JOIN pg_type t ON t.oid = con.contypid WHERE con.oid = d.objid)
      WHEN 'pg_trigger'::regclass THEN (SELECT c.relnamespace FROM pg_trigger tr JOIN pg_class c ON c.oid = tr.tgrelid WHERE tr.oid = d.objid)
      WHEN 'pg_attrdef'::regclass THEN (SELECT c.relnamespace FROM pg_attrdef a JOIN pg_class c ON c.oid = a.adrelid WHERE a.oid = d.objid)
      WHEN 'pg_policy'::regclass THEN (SELECT c.relnamespace FROM pg_policy pol JOIN pg_class c ON c.oid = pol.polrelid WHERE pol.oid = d.objid)
      WHEN 'pg_statistic_ext'::regclass THEN (SELECT c.relnamespace FROM pg_statistic_ext st JOIN pg_class c ON c.oid = st.stxrelid WHERE st.oid = d.objid)
      ELSE NULL END IS DISTINCT FROM (SELECT oid FROM target)
  UNION
  -- Partition/inheritance links crossing the boundary, in
  -- either direction: the external relation of the pair.
  SELECT 'pg_class'::regclass,
         CASE WHEN child.relnamespace IN (SELECT oid FROM target)
              THEN parent.oid ELSE child.oid END
  FROM pg_inherits i
  JOIN pg_class child ON child.oid = i.inhrelid
  JOIN pg_class parent ON parent.oid = i.inhparent
  WHERE (child.relnamespace IN (SELECT oid FROM target))
     <> (parent.relnamespace IN (SELECT oid FROM target))
)
SELECT COUNT(*) FROM external";

/// Wraps a sqlx error without printing it (see [`Error::Setup`]).
pub(crate) fn setup_error(operation: &'static str, err: sqlx::Error) -> Error {
    Error::Setup {
        operation,
        source: Box::new(err),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guard_accepts_test_token_names() {
        for name in [
            "relora_test",
            "test",
            "test_db",
            "my-test-db",
            "app.test",
            "TEST",
            "Test_Production",
        ] {
            assert!(check_guard(Some(name), false).is_ok(), "{name}");
        }
    }

    #[test]
    fn guard_refuses_substring_and_non_test_names() {
        for name in [
            Some("production"),
            Some("postgres"),
            Some("latest_production"),
            Some("contest"),
            Some("testing"),
            Some("mytestdb"),
            Some("test2"),
            Some("attest"),
            // Non-ASCII segments never satisfy the guard.
            Some("test_é"),
            Some("é_test"),
            Some("tést"),
            Some("testé_db"),
            None,
        ] {
            assert!(
                matches!(check_guard(name, false), Err(Error::UnsafeDatabase { .. })),
                "{name:?}"
            );
        }
    }

    #[test]
    fn guard_override_allows_anything() {
        assert!(check_guard(Some("production"), true).is_ok());
        assert!(check_guard(None, true).is_ok());
    }

    #[test]
    fn schema_name_validation() {
        assert!(validate_schema_name("my_schema1").is_ok());
        for bad in [
            "public",
            "PUBLIC",
            "Public",
            "pg_catalog",
            "Pg_Catalog",
            "pg_temp",
            "PG_temp",
            "information_schema",
            "INFORMATION_SCHEMA",
            "has-dash",
            "has space",
            "",
        ] {
            assert!(validate_schema_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_schema_name(&"a".repeat(64)).is_err());
    }

    #[test]
    fn generated_schema_names_are_unique_and_valid() {
        let first = generate_schema_name();
        let second = generate_schema_name();
        assert_ne!(first, second);
        assert!(first.starts_with("relora_test_"));
        assert!(validate_schema_name(&first).is_ok());
    }

    #[tokio::test]
    async fn setup_refuses_unsafe_url_without_connecting() {
        // Unroutable host: if the guard did not run first, this
        // would fail with a connection error instead.
        let err = TestDb::builder()
            .url("postgres://user:pass@127.0.0.1:1/production")
            .setup()
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::UnsafeDatabase { ref database } if database.as_deref() == Some("production")),
            "{err:?}"
        );
        assert!(!err.to_string().contains("pass"), "no URL echo: {err}");
    }

    #[tokio::test]
    async fn setup_rejects_malformed_url_without_echo() {
        let err = TestDb::builder()
            .url("not a url with secret-password")
            .setup()
            .await
            .unwrap_err();
        assert!(matches!(err, Error::InvalidConfig(_)), "{err:?}");
        assert!(!err.to_string().contains("secret-password"));
    }
}

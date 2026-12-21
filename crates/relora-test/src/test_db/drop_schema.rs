//! Isolated-schema teardown: external-dependents check
//! and `DROP SCHEMA` (split from `test_db.rs`).

use sqlx::postgres::PgPool;

use crate::error::{Error, Result};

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
pub(crate) fn inheritance_closure(schema: &str, tables: &[&str]) -> String {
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
/// [`super::TestDb::cleanup`], not a guarantee this function makes.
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

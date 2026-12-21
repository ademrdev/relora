//! Schema-drift checking against a live Postgres database:
//! introspection plus the core diff engine.
//!
//! [`check_schema`] is the library form of `relora check`: it
//! introspects one Postgres schema (default [`DEFAULT_SCHEMA`];
//! `search_path` is deliberately not consulted, so the checked
//! schema is always explicit) and diffs it against a
//! [`SchemaManifest`] built from model metadata. See
//! `relora_core::schema` for the manifest format, the type
//! mapping table, severities, and exit codes.
//!
//! Introspection reads `pg_catalog` with the schema name as a
//! bound parameter. Ordinary and partitioned tables are
//! included; views and materialized views are not (a model
//! mapped to a view reports as a missing table). Domain types
//! resolve recursively to their base type (domain over domain
//! over `bigint` checks as `i64`), including array element
//! domains; a domain's `NOT NULL` and default are inherited
//! by the column, exactly as Postgres applies them. Type
//! mapping requires the resolved type to live in
//! `pg_catalog` — for arrays, the resolved element type
//! (the array type of a domain lives in the domain's own
//! schema) — so a user type shadowing a builtin name
//! (`app."int8"`, scalar or array element) never checks as
//! the builtin, while an array of a domain over a builtin
//! does. A unique index counts only
//! when it is valid, single-key-column, non-partial, and
//! non-expression (`INCLUDE` columns are ignored); composite
//! unique constraints do not satisfy a single-column
//! `#[relora(unique)]`.

use relora_core::{
    ActualColumn, ActualSchema, ActualTable, ArrayElementType, ColumnFlags, ColumnType,
    DriftReport, Error, Result, SchemaManifest, diff_schema,
};
use sqlx::Row as _;

use crate::database::Database;
use crate::error_map::map_error;

/// Schema checked when the caller does not name one.
pub const DEFAULT_SCHEMA: &str = "public";

/// Checks `manifest` against the live `schema` in `db`.
///
/// # Errors
///
/// Returns [`Error::InvalidConfig`] for an invalid manifest or
/// a schema that does not exist, and the mapped database error
/// when introspection fails. Drift itself is not an error; it
/// is the returned [`DriftReport`] (see
/// [`DriftReport::exit_code`]).
#[tracing::instrument(skip_all, fields(schema = schema))]
pub async fn check_schema(
    db: &Database,
    manifest: &SchemaManifest,
    schema: &str,
) -> Result<DriftReport> {
    manifest.validate()?;
    let actual = introspect_schema(db, schema).await?;
    let report = diff_schema(manifest, &actual)?;
    tracing::info!(
        tables_checked = report.tables_checked,
        findings = report.findings.len(),
        drift = report.has_errors(),
        "schema check complete"
    );
    Ok(report)
}

/// Introspects one Postgres schema into [`ActualSchema`].
///
/// # Errors
///
/// Returns [`Error::InvalidConfig`] when `schema` is empty or
/// does not exist, and the mapped database error when a query
/// fails.
#[tracing::instrument(skip_all, fields(schema = schema))]
pub async fn introspect_schema(db: &Database, schema: &str) -> Result<ActualSchema> {
    if schema.is_empty() {
        return Err(Error::invalid_config("schema name must not be empty"));
    }
    if schema.chars().any(char::is_control) {
        // The name flows into reports/logs; never echo it.
        return Err(Error::invalid_config(
            "schema name must not contain control characters",
        ));
    }
    let pool = db.pool();
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)")
            .bind(schema)
            .fetch_one(pool)
            .await
            .map_err(|err| map_error("introspect schema", err))?;
    if !exists {
        return Err(Error::invalid_config(format!(
            "schema {schema} does not exist"
        )));
    }

    let mut tables = fetch_tables(pool, schema).await?;
    apply_keys(pool, schema, &mut tables).await?;
    Ok(ActualSchema {
        schema: schema.to_owned(),
        tables,
    })
}

/// Tables and columns of `schema`, in name/ordinal order.
async fn fetch_tables(pool: &sqlx::PgPool, schema: &str) -> Result<Vec<ActualTable>> {
    // Domain resolution is recursive (audit MEDIUM): a
    // domain over a domain over `bigint` must resolve to
    // `bigint`, a domain `NOT NULL` / default anywhere in
    // the chain applies to the column, and an array of a
    // domain resolves its element the same way. The
    // recursive CTE walks `typbasetype` from each declared
    // column type, accumulating `typnotnull` / `typdefault`,
    // and also seeds a walk for the array element type of
    // each resolved base type. `UNION` (not `ALL`) dedupes
    // seeds shared by many columns; each walk strictly
    // descends the domain chain, so it terminates.
    let column_rows = sqlx::query(
        "WITH RECURSIVE chain(root_oid, oid, not_null, has_default) AS ( \
           SELECT DISTINCT a.atttypid, a.atttypid, false, false \
           FROM pg_class c \
           JOIN pg_namespace n ON n.oid = c.relnamespace \
           JOIN pg_attribute a \
             ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
           WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') \
           UNION \
           SELECT CASE WHEN t.typtype = 'd' THEN ch.root_oid \
                       ELSE t.typelem END, \
                  CASE WHEN t.typtype = 'd' THEN t.typbasetype \
                       ELSE t.typelem END, \
                  CASE WHEN t.typtype = 'd' \
                       THEN ch.not_null OR t.typnotnull \
                       ELSE false END, \
                  CASE WHEN t.typtype = 'd' \
                       THEN ch.has_default OR t.typdefault IS NOT NULL \
                       ELSE false END \
           FROM chain ch JOIN pg_type t ON t.oid = ch.oid \
           WHERE t.typtype = 'd' OR t.typelem <> 0 \
         ), resolved AS ( \
           SELECT ch.root_oid, ch.oid AS base_oid, \
                  ch.not_null, ch.has_default \
           FROM chain ch JOIN pg_type t ON t.oid = ch.oid \
           WHERE t.typtype <> 'd' \
         ) \
         SELECT c.relname AS table_name, a.attname AS column_name, \
                t.typname AS udt_name, t.typcategory::text AS type_category, \
                tn.nspname AS udt_namespace, \
                e.typname AS element_udt_name, \
                en.nspname AS element_namespace, \
                format_type(a.atttypid, a.atttypmod) AS pg_type, \
                (a.attnotnull OR COALESCE(r.not_null, false)) AS not_null, \
                a.attndims::int AS ndims, \
                (a.attidentity <> '' OR a.attgenerated <> '') AS generated, \
                (d.adbin IS NOT NULL OR a.attidentity <> '' \
                 OR COALESCE(r.has_default, false)) AS has_default \
         FROM pg_class c \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         LEFT JOIN pg_attribute a \
           ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped \
         LEFT JOIN resolved r ON r.root_oid = a.atttypid \
         LEFT JOIN pg_type t ON t.oid = r.base_oid \
         LEFT JOIN pg_namespace tn ON tn.oid = t.typnamespace \
         LEFT JOIN resolved er ON er.root_oid = t.typelem \
         LEFT JOIN pg_type e ON e.oid = er.base_oid \
         LEFT JOIN pg_namespace en ON en.oid = e.typnamespace \
         LEFT JOIN pg_attrdef d ON d.adrelid = c.oid AND d.adnum = a.attnum \
         WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') \
         ORDER BY c.relname, a.attnum",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .map_err(|err| map_error("introspect schema columns", err))?;

    let mut tables: Vec<ActualTable> = Vec::new();
    for row in &column_rows {
        let table_name: String = get(row, "table_name")?;
        if tables
            .last()
            .is_none_or(|t: &ActualTable| t.name != table_name)
        {
            tables.push(ActualTable {
                name: table_name.clone(),
                columns: Vec::new(),
            });
        }
        let Some(column) = actual_column(row)? else {
            continue; // table with no columns
        };
        let table = tables.last_mut().ok_or_else(|| {
            Error::invalid_config("introspection returned a column without a table")
        })?;
        table.columns.push(column);
    }
    Ok(tables)
}

/// One introspected column row, or `None` for a table
/// with no columns (the `LEFT JOIN` placeholder row).
fn actual_column(row: &sqlx::postgres::PgRow) -> Result<Option<ActualColumn>> {
    let Some(column_name) = get::<Option<String>>(row, "column_name")? else {
        return Ok(None);
    };
    let udt_name: String = get(row, "udt_name")?;
    let type_category: String = get(row, "type_category")?;
    let udt_namespace: Option<String> = get(row, "udt_namespace")?;
    let element_udt: Option<String> = get(row, "element_udt_name")?;
    let element_namespace: Option<String> = get(row, "element_namespace")?;
    let ndims: i32 = get(row, "ndims")?;
    let mut flags = ColumnFlags::NONE;
    if !get::<bool>(row, "not_null")? {
        flags = flags.union(ColumnFlags::NULLABLE);
    }
    if get::<bool>(row, "generated")? {
        flags = flags.union(ColumnFlags::GENERATED);
    }
    if get::<bool>(row, "has_default")? {
        flags = flags.union(ColumnFlags::HAS_DEFAULT);
    }
    Ok(Some(
        ActualColumn::new(
            column_name,
            map_pg_type(
                &udt_name,
                &type_category,
                udt_namespace.as_deref(),
                element_udt.as_deref(),
                element_namespace.as_deref(),
                ndims,
            ),
            get::<String>(row, "pg_type")?,
        )
        .with_flags(flags),
    ))
}

/// Marks primary-key and single-column-unique columns.
async fn apply_keys(pool: &sqlx::PgPool, schema: &str, tables: &mut [ActualTable]) -> Result<()> {
    let key_rows = sqlx::query(
        "SELECT c.relname AS table_name, a.attname AS column_name, \
                i.indisprimary AS is_primary \
         FROM pg_index i \
         JOIN pg_class c ON c.oid = i.indrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         JOIN LATERAL unnest(string_to_array(i.indkey::text, ' ')::int[]) \
              WITH ORDINALITY AS k(attnum, pos) \
           ON k.pos <= i.indnkeyatts \
         JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum = k.attnum \
         WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') AND i.indisvalid \
           AND (i.indisprimary \
                OR (i.indisunique AND i.indnkeyatts = 1 \
                    AND i.indpred IS NULL AND i.indexprs IS NULL))",
    )
    .bind(schema)
    .fetch_all(pool)
    .await
    .map_err(|err| map_error("introspect schema keys", err))?;

    // Hash index by (table, column), not a scan per key
    // row: introspection stays linear in schema size.
    let mut index: std::collections::HashMap<(String, String), (usize, usize)> =
        std::collections::HashMap::new();
    for (table_index, table) in tables.iter().enumerate() {
        for (column_index, column) in table.columns.iter().enumerate() {
            index
                .entry((table.name.clone(), column.name.clone()))
                .or_insert((table_index, column_index));
        }
    }
    for row in &key_rows {
        let table_name: String = get(row, "table_name")?;
        let column_name: String = get(row, "column_name")?;
        let is_primary: bool = get(row, "is_primary")?;
        if let Some(&(table_index, column_index)) = index.get(&(table_name, column_name)) {
            let column = &mut tables[table_index].columns[column_index];
            let flag = if is_primary {
                ColumnFlags::PRIMARY_KEY
            } else {
                ColumnFlags::UNIQUE
            };
            column.flags = column.flags.union(flag);
        }
    }
    Ok(())
}

fn get<'r, T>(row: &'r sqlx::postgres::PgRow, column: &str) -> Result<T>
where
    T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>,
{
    row.try_get(column)
        .map_err(|err| map_error("introspect schema", err))
}

/// Maps a Postgres type (by `pg_type.typname`, already
/// domain-resolved) to the model type it satisfies.
/// `Unknown` never matches a known model type. See the
/// mapping table in `relora_core::schema`.
///
/// The resolved type — and, for arrays, the resolved
/// element type — must live in `pg_catalog` (audit
/// MEDIUM): a user schema can shadow a builtin name
/// (`CREATE TYPE app."int8" AS ENUM (...)`), and matching
/// by `typname` alone would check that enum column as
/// `i64`. A shadow type maps to `Unknown` and reports as
/// a type mismatch, exactly like any other unmapped type.
///
/// Arrays are the one exemption from the type's own
/// namespace check (audit HIGH): the array type of a
/// domain lives in the domain's schema (`app._score` for
/// `app.score[]`), not `pg_catalog`, so guarding on the
/// array namespace before the array branch mapped every
/// array-of-domain column to `Unknown`. An array's
/// identity is its element type, so for category `A`
/// only the resolved element's namespace is checked —
/// a shadow element (`app."int8"[]`) still maps to
/// `Unknown`, while `app.score[]` over `bigint` maps to
/// `Array(I64)`.
fn map_pg_type(
    udt_name: &str,
    type_category: &str,
    udt_namespace: Option<&str>,
    element_udt: Option<&str>,
    element_namespace: Option<&str>,
    ndims: i32,
) -> ColumnType {
    if type_category == "A" {
        if ndims > 1 || element_namespace != Some("pg_catalog") {
            return ColumnType::Unknown; // multi-dimensional / shadow element
        }
        return element_udt
            .and_then(map_element_type)
            .map_or(ColumnType::Unknown, ColumnType::Array);
    }
    if udt_namespace != Some("pg_catalog") {
        return ColumnType::Unknown;
    }
    match udt_name {
        "bool" => ColumnType::Bool,
        "int2" => ColumnType::I16,
        "int4" => ColumnType::I32,
        "int8" => ColumnType::I64,
        "float4" => ColumnType::F32,
        "float8" => ColumnType::F64,
        // varchar/bpchar lengths are not checked; text enums
        // are stored as one of these.
        "text" | "varchar" | "bpchar" => ColumnType::Text,
        "bytea" => ColumnType::Bytes,
        "uuid" => ColumnType::Uuid,
        // Naive timestamp/timetz/plain json deliberately do
        // not match: decoding them is an error too.
        "timestamptz" => ColumnType::Timestamp,
        "date" => ColumnType::Date,
        "time" => ColumnType::Time,
        "jsonb" => ColumnType::Json,
        _ => ColumnType::Unknown,
    }
}

fn map_element_type(udt_name: &str) -> Option<ArrayElementType> {
    Some(match udt_name {
        "bool" => ArrayElementType::Bool,
        "int2" => ArrayElementType::I16,
        "int4" => ArrayElementType::I32,
        "int8" => ArrayElementType::I64,
        "float4" => ArrayElementType::F32,
        "float8" => ArrayElementType::F64,
        "text" | "varchar" | "bpchar" => ArrayElementType::Text,
        "bytea" => ArrayElementType::Bytes,
        "uuid" => ArrayElementType::Uuid,
        "timestamptz" => ArrayElementType::Timestamp,
        "date" => ArrayElementType::Date,
        "time" => ArrayElementType::Time,
        "jsonb" => ArrayElementType::Json,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_type_mapping() {
        for (udt, expected) in [
            ("bool", ColumnType::Bool),
            ("int2", ColumnType::I16),
            ("int4", ColumnType::I32),
            ("int8", ColumnType::I64),
            ("float4", ColumnType::F32),
            ("float8", ColumnType::F64),
            ("text", ColumnType::Text),
            ("varchar", ColumnType::Text),
            ("bpchar", ColumnType::Text),
            ("bytea", ColumnType::Bytes),
            ("uuid", ColumnType::Uuid),
            ("timestamptz", ColumnType::Timestamp),
            ("date", ColumnType::Date),
            ("time", ColumnType::Time),
            ("jsonb", ColumnType::Json),
            // Deliberate non-matches.
            ("timestamp", ColumnType::Unknown),
            ("timetz", ColumnType::Unknown),
            ("json", ColumnType::Unknown),
            ("numeric", ColumnType::Unknown),
            ("inet", ColumnType::Unknown),
            ("mood", ColumnType::Unknown), // real enum type
        ] {
            assert_eq!(
                map_pg_type(udt, "U", Some("pg_catalog"), None, None, 0),
                expected,
                "{udt}"
            );
        }
    }

    /// Regression (audit MEDIUM): a user-schema type
    /// shadowing a builtin name never maps as the builtin,
    /// scalar or array element.
    #[test]
    fn shadow_types_do_not_map_as_builtins() {
        for namespace in [Some("app"), Some("public"), None] {
            assert_eq!(
                map_pg_type("int8", "U", namespace, None, None, 0),
                ColumnType::Unknown,
                "{namespace:?}"
            );
            assert_eq!(
                map_pg_type("text", "U", namespace, None, None, 0),
                ColumnType::Unknown,
                "{namespace:?}"
            );
        }
        // Array type in pg_catalog but element shadowed.
        assert_eq!(
            map_pg_type(
                "_int8",
                "A",
                Some("pg_catalog"),
                Some("int8"),
                Some("app"),
                1
            ),
            ColumnType::Unknown
        );
        // Array of a shadow: the array type lives in the
        // shadow's schema and the element is the shadow —
        // still Unknown, via the element check.
        assert_eq!(
            map_pg_type("_int8", "A", Some("app"), Some("int8"), Some("app"), 1),
            ColumnType::Unknown
        );
        // Element namespace missing entirely: Unknown.
        assert_eq!(
            map_pg_type("_int8", "A", Some("app"), Some("int8"), None, 1),
            ColumnType::Unknown
        );
    }

    /// Regression (audit HIGH): an array of a domain maps
    /// by its resolved element type. The array type itself
    /// (`app._score`) lives in the domain's schema, not
    /// `pg_catalog`, so the shadow guard must not reject
    /// it before the array branch — only the element
    /// namespace is checked.
    #[test]
    fn array_of_domain_maps_by_element_type() {
        assert_eq!(
            map_pg_type(
                "_score",
                "A",
                Some("app"),
                Some("int8"),
                Some("pg_catalog"),
                1
            ),
            ColumnType::Array(ArrayElementType::I64)
        );
        assert_eq!(
            map_pg_type(
                "_label",
                "A",
                Some("public"),
                Some("text"),
                Some("pg_catalog"),
                1
            ),
            ColumnType::Array(ArrayElementType::Text)
        );
        // Multi-dimensional domain arrays still never match.
        assert_eq!(
            map_pg_type(
                "_score",
                "A",
                Some("app"),
                Some("int8"),
                Some("pg_catalog"),
                2
            ),
            ColumnType::Unknown
        );
    }

    #[test]
    fn array_type_mapping() {
        assert_eq!(
            map_pg_type(
                "_int8",
                "A",
                Some("pg_catalog"),
                Some("int8"),
                Some("pg_catalog"),
                1
            ),
            ColumnType::Array(ArrayElementType::I64)
        );
        assert_eq!(
            map_pg_type(
                "_varchar",
                "A",
                Some("pg_catalog"),
                Some("varchar"),
                Some("pg_catalog"),
                1
            ),
            ColumnType::Array(ArrayElementType::Text)
        );
        assert_eq!(
            map_pg_type(
                "_timestamptz",
                "A",
                Some("pg_catalog"),
                Some("timestamptz"),
                Some("pg_catalog"),
                1
            ),
            ColumnType::Array(ArrayElementType::Timestamp)
        );
        assert_eq!(
            map_pg_type(
                "_jsonb",
                "A",
                Some("pg_catalog"),
                Some("jsonb"),
                Some("pg_catalog"),
                1
            ),
            ColumnType::Array(ArrayElementType::Json)
        );
        // Multi-dimensional and unmapped elements never match.
        assert_eq!(
            map_pg_type(
                "_int8",
                "A",
                Some("pg_catalog"),
                Some("int8"),
                Some("pg_catalog"),
                2
            ),
            ColumnType::Unknown
        );
        assert_eq!(
            map_pg_type(
                "_numeric",
                "A",
                Some("pg_catalog"),
                Some("numeric"),
                Some("pg_catalog"),
                1
            ),
            ColumnType::Unknown
        );
    }
}

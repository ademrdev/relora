//! SQL generation primitives shared by the builder and Active
//! Record layers.
//!
//! All values are bound as `$n` parameters; identifiers are
//! validated and double-quoted. These functions are pure: same
//! inputs, same SQL and parameter list, which keeps them unit
//! testable without a database.

use std::fmt::Write as _;

use crate::condition::{Condition, Order};
use crate::error::{Error, Result};
use crate::meta::TableMeta;
use crate::value::Value;

/// Maximum identifier length in bytes. Postgres truncates
/// identifiers at 63 bytes, which would silently alias distinct
/// long names, so longer names are rejected instead.
pub const MAX_IDENTIFIER_BYTES: usize = 63;

/// Validates and double-quotes an identifier (table or column name).
///
/// Only `[A-Za-z_][A-Za-z0-9_]*` up to
/// [`MAX_IDENTIFIER_BYTES`] bytes is accepted. Model metadata comes
/// from derive attributes, so anything else is a bug or an injection
/// attempt and is rejected rather than escaped. The error does not
/// echo the rejected name.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for empty, over-long, or
/// non-identifier names.
pub fn quote_ident(name: &str) -> Result<String> {
    let mut chars = name.chars();
    let valid = name.len() <= MAX_IDENTIFIER_BYTES
        && match chars.next() {
            Some(first) => {
                (first.is_ascii_alphabetic() || first == '_')
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
            }
            None => false,
        };
    if valid {
        Ok(format!("\"{name}\""))
    } else {
        Err(Error::invalid_query(format!(
            "invalid SQL identifier ({} bytes): expected              [A-Za-z_][A-Za-z0-9_]* up to {MAX_IDENTIFIER_BYTES} bytes",
            name.len()
        )))
    }
}

/// Validates that every assigned column belongs to `table`.
fn check_columns_belong(table: &TableMeta, values: &[(&'static str, Value)]) -> Result<()> {
    for (name, _) in values {
        if table.column(name).is_none() {
            return Err(Error::invalid_query(format!(
                "column {name} does not belong to table {}",
                table.name
            )));
        }
    }
    Ok(())
}

/// Comma-separated quoted column list for `SELECT` / `RETURNING`,
/// in metadata order.
pub(crate) fn column_list(table: &TableMeta) -> Result<String> {
    let mut out = String::new();
    for (i, column) in table.columns.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        out.push_str(&quote_ident(column.name)?);
    }
    Ok(out)
}

/// Builds a `SELECT <columns> FROM <table>` with optional filters,
/// ordering, and bound `LIMIT`/`OFFSET`.
///
/// Returns the SQL and its parameter values in placeholder order.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers.
pub fn select_sql(
    table: &TableMeta,
    conditions: &[Condition],
    order: &[Order],
    limit: Option<u64>,
    offset: Option<u64>,
) -> Result<(String, Vec<Value>)> {
    let mut params: Vec<Value> = Vec::new();
    let mut sql = format!(
        "SELECT {} FROM {}",
        column_list(table)?,
        quote_ident(table.name)?
    );
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    if !order.is_empty() {
        sql.push_str(" ORDER BY ");
        for (i, term) in order.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&term.to_sql()?);
        }
    }
    if let Some(limit) = limit {
        params.push(limit_value(limit)?);
        let _ = write!(sql, " LIMIT ${}", params.len());
    }
    if let Some(offset) = offset {
        params.push(limit_value(offset)?);
        let _ = write!(sql, " OFFSET ${}", params.len());
    }
    Ok((sql, params))
}

/// Converts a limit/offset to a bindable `i64`, rejecting overflow.
fn limit_value(n: u64) -> Result<Value> {
    i64::try_from(n)
        .map(Value::I64)
        .map_err(|_| Error::invalid_query("limit/offset exceeds i64 range"))
}

/// Builds an `INSERT` for the given column values.
///
/// With no values this renders `INSERT INTO t DEFAULT VALUES`.
/// `returning` appends `RETURNING <all columns>` so the caller can
/// decode the stored row (generated keys, defaults, timestamps).
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid or duplicate
/// identifiers, or a column that does not belong to `table`.
pub fn insert_sql(
    table: &TableMeta,
    values: &[(&'static str, Value)],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    check_unique_columns(values)?;
    check_columns_belong(table, values)?;
    let mut sql = format!("INSERT INTO {}", quote_ident(table.name)?);
    let mut params: Vec<Value> = Vec::with_capacity(values.len());
    if values.is_empty() {
        sql.push_str(" DEFAULT VALUES");
    } else {
        sql.push_str(" (");
        for (i, (name, _)) in values.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            sql.push_str(&quote_ident(name)?);
        }
        sql.push_str(") VALUES (");
        for (i, (_, value)) in values.iter().enumerate() {
            if i > 0 {
                sql.push_str(", ");
            }
            params.push(value.clone());
            let _ = write!(sql, "${}", params.len());
        }
        sql.push(')');
    }
    if returning {
        sql.push_str(" RETURNING ");
        sql.push_str(&column_list(table)?);
    }
    Ok((sql, params))
}

/// Builds an `UPDATE ... SET ... WHERE <conditions>`.
///
/// Assignment placeholders come first; condition placeholders
/// continue after them. `returning` appends
/// `RETURNING <all columns>`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] when there is nothing to set, or
/// for invalid or duplicate identifiers, or a column that does not
/// belong to `table`.
pub fn update_sql(
    table: &TableMeta,
    sets: &[(&'static str, Value)],
    conditions: &[Condition],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    if sets.is_empty() {
        return Err(Error::invalid_query("update has no fields to set"));
    }
    check_unique_columns(sets)?;
    check_columns_belong(table, sets)?;
    let mut params: Vec<Value> = Vec::with_capacity(sets.len());
    let mut sql = format!("UPDATE {} SET ", quote_ident(table.name)?);
    for (i, (name, value)) in sets.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push_str(&quote_ident(name)?);
        params.push(value.clone());
        let _ = write!(sql, " = ${}", params.len());
    }
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    if returning {
        sql.push_str(" RETURNING ");
        sql.push_str(&column_list(table)?);
    }
    Ok((sql, params))
}

/// Builds a `DELETE FROM <table> WHERE <conditions>`, optionally
/// with `RETURNING <all columns>`.
///
/// # Errors
///
/// Returns [`Error::InvalidQuery`] for invalid identifiers.
pub fn delete_sql(
    table: &TableMeta,
    conditions: &[Condition],
    returning: bool,
) -> Result<(String, Vec<Value>)> {
    let mut params: Vec<Value> = Vec::new();
    let mut sql = format!("DELETE FROM {}", quote_ident(table.name)?);
    let filters = Condition::write_all(conditions, &mut params)?;
    if !filters.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&filters);
    }
    if returning {
        sql.push_str(" RETURNING ");
        sql.push_str(&column_list(table)?);
    }
    Ok((sql, params))
}

/// Rejects duplicate column names in an assignment list.
fn check_unique_columns(values: &[(&'static str, Value)]) -> Result<()> {
    for (i, (name, _)) in values.iter().enumerate() {
        if values[..i].iter().any(|(seen, _)| seen == name) {
            return Err(Error::invalid_query(format!(
                "duplicate column {name} in assignment list"
            )));
        }
    }
    Ok(())
}

/// A raw SQL string the caller asserts is safe to execute.
///
/// This is the escape hatch for queries the builder cannot express.
/// Wrapping a string in `AssertSqlSafe` is the caller asserting the
/// SQL contains no untrusted interpolation; values must still be
/// passed as bound parameters, never formatted into the string.
/// The name mirrors sqlx's `AssertSqlSafe` so the obligation is
/// visible at every call site and greppable in review.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AssertSqlSafe<'a>(pub &'a str);

impl<'a> AssertSqlSafe<'a> {
    /// The asserted-safe SQL text.
    #[must_use]
    pub const fn as_str(&self) -> &'a str {
        self.0
    }
}

/// Where an [`Sql`] string came from.
///
/// Provenance is part of the value so executors with stricter
/// rules than the general boundary can enforce them: the
/// rollback-only executor in `relora-test`, for example, rejects
/// [`SqlProvenance::Asserted`] SQL outright, because asserted raw
/// SQL could contain `COMMIT` and silently break rollback
/// isolation. Generated builder/Active Record SQL is the only
/// SQL such an executor accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SqlProvenance {
    /// Generated by Relora's builder/Active Record code; safe by
    /// construction, every value a bound parameter.
    Generated,
    /// Hand-written SQL the caller asserted safe via
    /// [`AssertSqlSafe`]. The assertion covers injection safety
    /// only — asserted SQL may still contain transaction control
    /// (`COMMIT`, `ROLLBACK`, `BEGIN`), `SET`, or DDL, so
    /// restricted executors may refuse it.
    Asserted,
}

/// SQL text cleared for execution through
/// [`Executor`](crate::Executor).
///
/// There are exactly two ways to obtain one:
///
/// - Relora's own builder/Active Record code wraps the SQL it
///   generated (crate-private constructor; generated SQL is safe
///   by construction and every value is a bound parameter).
/// - Caller code converts an [`AssertSqlSafe`]:
///   `AssertSqlSafe(sql).into()`. That conversion is the greppable
///   assertion that the string contains no untrusted interpolation.
///
/// A bare `&str` deliberately does not convert, so raw SQL can
/// never reach an executor without the assertion being visible at
/// the call site:
///
/// ```compile_fail
/// fn misuse<'a, E: relora_core::Executor>(executor: &'a E) {
///     let _ = executor.execute("COMMIT", vec![]);
/// }
/// ```
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Sql<'a> {
    text: &'a str,
    provenance: SqlProvenance,
}

impl<'a> Sql<'a> {
    /// Wraps SQL generated by Relora itself. Crate-private: user
    /// code must go through [`AssertSqlSafe`].
    pub(crate) const fn from_generated(sql: &'a str) -> Self {
        Self {
            text: sql,
            provenance: SqlProvenance::Generated,
        }
    }

    /// The SQL text.
    #[must_use]
    pub const fn as_str(&self) -> &'a str {
        self.text
    }

    /// Whether Relora generated this SQL or the caller asserted
    /// a hand-written string safe. Restricted executors (such as
    /// the rollback-only executor in `relora-test`) reject
    /// [`SqlProvenance::Asserted`] SQL; see [`SqlProvenance`].
    #[must_use]
    pub const fn provenance(&self) -> SqlProvenance {
        self.provenance
    }

    /// `true` for hand-written SQL asserted via
    /// [`AssertSqlSafe`], `false` for Relora-generated SQL.
    #[must_use]
    pub const fn is_asserted(&self) -> bool {
        matches!(self.provenance, SqlProvenance::Asserted)
    }
}

impl<'a> From<AssertSqlSafe<'a>> for Sql<'a> {
    fn from(asserted: AssertSqlSafe<'a>) -> Self {
        Self {
            text: asserted.0,
            provenance: SqlProvenance::Asserted,
        }
    }
}

/// Redacted `Debug`: length only, since asserted raw SQL may embed
/// literals the caller chose to write.
impl std::fmt::Debug for Sql<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Sql(<redacted, {} bytes>)", self.text.len())
    }
}

/// Redacted `Debug` for the same reason as [`Sql`].
impl std::fmt::Debug for AssertSqlSafe<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AssertSqlSafe(<redacted, {} bytes>)", self.0.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::condition::{Direction, Op};
    use crate::meta::ColumnMeta;

    const COLUMNS: &[ColumnMeta] = &[
        ColumnMeta::new("id", "id"),
        ColumnMeta::new("email", "email"),
        ColumnMeta::new("age", "age"),
    ];
    const TABLE: TableMeta = TableMeta {
        name: "users",
        columns: COLUMNS,
    };

    #[test]
    fn quote_ident_validates() {
        assert_eq!(quote_ident("users").unwrap(), "\"users\"");
        assert_eq!(quote_ident("_x9").unwrap(), "\"_x9\"");
        for bad in ["", "9lives", "a b", "a\"b", "a;b", "a-b", "é"] {
            assert!(quote_ident(bad).is_err(), "{bad:?} must be rejected");
        }
        // Postgres truncates identifiers at 63 bytes; reject longer
        // names instead of silently aliasing, without echoing them.
        assert!(quote_ident(&"a".repeat(63)).is_ok());
        let long = "b".repeat(64);
        let err = quote_ident(&long).unwrap_err();
        assert!(!err.to_string().contains(&long), "{err}");
    }

    #[test]
    fn sql_only_from_assertion_or_generated() {
        let sql: Sql<'_> = AssertSqlSafe("SELECT 1").into();
        assert_eq!(sql.as_str(), "SELECT 1");
        // Provenance distinguishes asserted raw SQL (which may
        // contain COMMIT) from generated SQL, so restricted
        // executors can reject the former.
        assert_eq!(sql.provenance(), SqlProvenance::Asserted);
        assert!(sql.is_asserted());
        let generated = Sql::from_generated("SELECT 1");
        assert_eq!(generated.provenance(), SqlProvenance::Generated);
        assert!(!generated.is_asserted());
        assert_ne!(sql, generated);
        assert!(!format!("{sql:?}").contains("SELECT"));
        assert!(!format!("{:?}", AssertSqlSafe("SELECT secret")).contains("secret"));
    }

    #[test]
    fn select_with_filter_order_limit_offset() {
        let cond = Condition::Comparison {
            column: "age",
            op: Op::Ge,
            value: Value::I32(18),
        };
        let (sql, params) = select_sql(
            &TABLE,
            &[cond],
            &[Order {
                column: "email",
                direction: Direction::Asc,
            }],
            Some(10),
            Some(20),
        )
        .unwrap();
        assert_eq!(
            sql,
            "SELECT \"id\", \"email\", \"age\" FROM \"users\" \
             WHERE \"age\" >= $1 ORDER BY \"email\" ASC LIMIT $2 OFFSET $3"
        );
        assert_eq!(params, vec![Value::I32(18), Value::I64(10), Value::I64(20)]);
    }

    #[test]
    fn select_bare_and_limit_overflow() {
        let (sql, params) = select_sql(&TABLE, &[], &[], None, None).unwrap();
        assert_eq!(sql, "SELECT \"id\", \"email\", \"age\" FROM \"users\"");
        assert_eq!(params.len(), 0);
        assert!(select_sql(&TABLE, &[], &[], Some(u64::MAX), None).is_err());
    }

    #[test]
    fn insert_values_and_default_values() {
        let (sql, params) = insert_sql(
            &TABLE,
            &[
                ("email", Value::Text("a@b.c".to_owned())),
                ("age", Value::I32(3)),
            ],
            true,
        )
        .unwrap();
        assert_eq!(
            sql,
            "INSERT INTO \"users\" (\"email\", \"age\") VALUES ($1, $2) \
             RETURNING \"id\", \"email\", \"age\""
        );
        assert_eq!(params.len(), 2);

        let (sql, params) = insert_sql(&TABLE, &[], false).unwrap();
        assert_eq!(sql, "INSERT INTO \"users\" DEFAULT VALUES");
        assert_eq!(params.len(), 0);

        let dup = insert_sql(
            &TABLE,
            &[("age", Value::I32(1)), ("age", Value::I32(2))],
            false,
        );
        assert!(dup.is_err());

        // Columns must belong to the table metadata.
        let foreign = insert_sql(&TABLE, &[("nope", Value::I32(1))], false);
        assert!(matches!(foreign, Err(Error::InvalidQuery { .. })));
        let foreign_update = update_sql(&TABLE, &[("nope", Value::I32(1))], &[], false);
        assert!(matches!(foreign_update, Err(Error::InvalidQuery { .. })));
    }

    #[test]
    fn update_placeholders_continue_into_where() {
        let cond = Condition::Comparison {
            column: "id",
            op: Op::Eq,
            value: Value::I64(7),
        };
        let (sql, params) = update_sql(
            &TABLE,
            &[("email", Value::Text("x@y.z".to_owned()))],
            &[cond],
            true,
        )
        .unwrap();
        assert_eq!(
            sql,
            "UPDATE \"users\" SET \"email\" = $1 WHERE \"id\" = $2 \
             RETURNING \"id\", \"email\", \"age\""
        );
        assert_eq!(params.len(), 2);
        assert!(update_sql(&TABLE, &[], &[], false).is_err());
    }

    #[test]
    fn delete_with_condition() {
        let cond = Condition::Comparison {
            column: "id",
            op: Op::Eq,
            value: Value::I64(7),
        };
        let (sql, params) = delete_sql(&TABLE, &[cond], false).unwrap();
        assert_eq!(sql, "DELETE FROM \"users\" WHERE \"id\" = $1");
        assert_eq!(params, vec![Value::I64(7)]);
    }
}

//! Typed filter conditions and ordering.
//!
//! Conditions are built from typed column constants
//! (`User::AGE.gt(18)`) and render to parameterized SQL: values are
//! always bound parameters (`$n` on Postgres, `?` on SQLite),
//! never interpolated. Identifiers come from model metadata and
//! are quoted after validation.

use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::sql::write_quoted_ident;
use crate::value::Value;

/// Bound-parameter budget for one statement's `IN` list on
/// Postgres, safely under its 65,535 parameter limit (the same
/// budget bulk inserts use; SQLite's budget is lower, see
/// [`Dialect::max_params`]). Larger lists are
/// [`Error::InvalidQuery`] at render time instead of a
/// driver/protocol error at execution; chunk the list or use a
/// join against a temp table.
pub(crate) const MAX_IN_PARAMS: usize = 60_000;

/// Comparison operator for a [`Condition::Comparison`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Op {
    /// `=`
    Eq,
    /// `<>`
    Ne,
    /// `>`
    Gt,
    /// `>=`
    Ge,
    /// `<`
    Lt,
    /// `<=`
    Le,
    /// `LIKE`
    Like,
    /// `ILIKE` (case-insensitive; native on Postgres, rendered
    /// as `LOWER(col) LIKE LOWER(?)` on SQLite, which folds
    /// ASCII only).
    ILike,
}

impl Op {
    /// SQL spelling of the operator.
    #[must_use]
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Eq => "=",
            Self::Ne => "<>",
            Self::Gt => ">",
            Self::Ge => ">=",
            Self::Lt => "<",
            Self::Le => "<=",
            Self::Like => "LIKE",
            Self::ILike => "ILIKE",
        }
    }
}

/// A boolean filter over one model's columns.
///
/// Build conditions from column constants and combine them with
/// [`Condition::and`] / [`Condition::or`] / [`Condition::negate`].
/// Rendering parenthesizes every composite node, so precedence is
/// never ambiguous.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Condition {
    /// `"column" <op> $n`.
    Comparison {
        /// Database column name.
        column: &'static str,
        /// Comparison operator.
        op: Op,
        /// Bound value.
        value: Value,
    },
    /// `"column" IS NULL` or `IS NOT NULL` when `negated`.
    IsNull {
        /// Database column name.
        column: &'static str,
        /// `true` for `IS NOT NULL`.
        negated: bool,
    },
    /// `"column" IN ($1, $2, ...)`. An empty list renders as
    /// `FALSE` (matches nothing) with no parameters. `Null`
    /// entries render as an additional `OR "column" IS NULL`
    /// (plain `IN` never matches NULL).
    In {
        /// Database column name.
        column: &'static str,
        /// Bound values.
        values: Vec<Value>,
    },
    /// Both sides must hold.
    And(Box<Condition>, Box<Condition>),
    /// Either side may hold.
    Or(Box<Condition>, Box<Condition>),
    /// Negation of the inner condition.
    Not(Box<Condition>),
}

impl Condition {
    /// Combines two conditions with `AND`.
    #[must_use]
    pub fn and(self, other: Condition) -> Condition {
        Condition::And(Box::new(self), Box::new(other))
    }

    /// Combines two conditions with `OR`.
    #[must_use]
    pub fn or(self, other: Condition) -> Condition {
        Condition::Or(Box::new(self), Box::new(other))
    }

    /// Negates this condition. Also available as `!condition`.
    #[must_use]
    pub fn negate(self) -> Condition {
        Condition::Not(Box::new(self))
    }

    /// Renders this condition into `out`, appending bound values to
    /// `params`. Placeholders are numbered by position in `params`
    /// (`$1`-based), so callers may pre-seed `params` (for example
    /// with `UPDATE` assignments) and placeholders continue after
    /// them.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] for an invalid column
    /// identifier in the metadata, or an `IN` list that would push
    /// the statement past the bound-parameter budget.
    pub fn write_sql(&self, out: &mut String, params: &mut Vec<Value>) -> Result<()> {
        self.write_sql_for(Dialect::Postgres, out, params)
    }

    /// Like [`Condition::write_sql`], rendering placeholders and
    /// operators for `dialect`.
    ///
    /// # Errors
    ///
    /// See [`Condition::write_sql`].
    pub fn write_sql_for(
        &self,
        dialect: Dialect,
        out: &mut String,
        params: &mut Vec<Value>,
    ) -> Result<()> {
        self.write_sql_qualified(dialect, out, params, None)
    }

    /// Like [`Condition::write_sql`], but every column reference
    /// is qualified with a table alias (`"t0"."age"`), for join
    /// statements where both tables may have same-named columns.
    /// The qualifier is a Relora-chosen alias, validated and
    /// quoted like any identifier.
    pub(crate) fn write_sql_qualified(
        &self,
        dialect: Dialect,
        out: &mut String,
        params: &mut Vec<Value>,
        qualifier: Option<&str>,
    ) -> Result<()> {
        match self {
            // `= NULL` / `<> NULL` never match in SQL; equality
            // against NULL renders as IS [NOT] NULL with no bound
            // parameter, so `Column::eq(None)` does what callers
            // mean.
            Self::Comparison {
                column,
                op: Op::Eq,
                value: Value::Null,
            } => {
                write_qualified_column(out, qualifier, column)?;
                out.push_str(" IS NULL");
                Ok(())
            }
            Self::Comparison {
                column,
                op: Op::Ne,
                value: Value::Null,
            } => {
                write_qualified_column(out, qualifier, column)?;
                out.push_str(" IS NOT NULL");
                Ok(())
            }
            Self::Comparison { column, op, value } => {
                write_comparison(dialect, out, params, qualifier, column, *op, value)
            }
            Self::IsNull { column, negated } => {
                write_qualified_column(out, qualifier, column)?;
                out.push_str(if *negated { " IS NOT NULL" } else { " IS NULL" });
                Ok(())
            }
            Self::In { column, values } => {
                if values.is_empty() {
                    out.push_str("FALSE");
                    return Ok(());
                }
                // NULL in an IN list never matches via IN itself;
                // render it as an explicit OR IS NULL so
                // `in_list([Some(x), None])` matches NULL rows too.
                // Count first, then render in a second pass: no
                // intermediate vector of bound references, and
                // both output buffers are reserved exactly once.
                let bound_len = values.iter().filter(|v| !v.is_null()).count();
                let has_null = bound_len != values.len();
                if params.len() + bound_len > dialect.max_params() {
                    return Err(Error::invalid_query(format!(
                        "in_list of {bound_len} values exceeds the {} bound-parameter budget; chunk the list",
                        dialect.max_params()
                    )));
                }
                if bound_len == 0 {
                    write_qualified_column(out, qualifier, column)?;
                    out.push_str(" IS NULL");
                    return Ok(());
                }
                // Reserve the rendered size up front so the
                // list renders in one allocation, sized by
                // the actual placeholder width: `?` on
                // SQLite, `$<index>` on Postgres (the widest
                // index this list reaches), plus the `, `
                // separator and the column/keyword framing.
                // (bound_len is already budget-checked above,
                // so this cannot overflow.)
                let placeholder_len = match dialect {
                    // `$` plus the widest index's digits
                    // (the sum is at least 1 here).
                    Dialect::Postgres => 2 + (params.len() + bound_len).ilog10() as usize,
                    Dialect::Sqlite => 1,
                };
                out.reserve(bound_len * (placeholder_len + 2) + column.len() + 16);
                params.reserve(bound_len);
                if has_null {
                    out.push('(');
                }
                write_qualified_column(out, qualifier, column)?;
                out.push_str(" IN (");
                let mut first = true;
                for value in values.iter().filter(|v| !v.is_null()) {
                    if first {
                        first = false;
                    } else {
                        out.push_str(", ");
                    }
                    params.push(value.clone());
                    dialect.write_placeholder(out, params.len());
                }
                out.push(')');
                if has_null {
                    out.push_str(" OR ");
                    write_qualified_column(out, qualifier, column)?;
                    out.push_str(" IS NULL)");
                }
                Ok(())
            }
            Self::And(left, right) => {
                out.push('(');
                left.write_sql_qualified(dialect, out, params, qualifier)?;
                out.push_str(" AND ");
                right.write_sql_qualified(dialect, out, params, qualifier)?;
                out.push(')');
                Ok(())
            }
            Self::Or(left, right) => {
                out.push('(');
                left.write_sql_qualified(dialect, out, params, qualifier)?;
                out.push_str(" OR ");
                right.write_sql_qualified(dialect, out, params, qualifier)?;
                out.push(')');
                Ok(())
            }
            Self::Not(inner) => {
                out.push_str("(NOT ");
                inner.write_sql_qualified(dialect, out, params, qualifier)?;
                out.push(')');
                Ok(())
            }
        }
    }

    /// Renders a list of conditions joined by `AND` (the builder's
    /// filter list). Returns an empty string for no conditions.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] for invalid identifiers.
    pub fn write_all(conditions: &[Condition], params: &mut Vec<Value>) -> Result<String> {
        Self::write_all_for(Dialect::Postgres, conditions, params)
    }

    /// Like [`Condition::write_all`], rendering for `dialect`.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidQuery`] for invalid identifiers.
    pub fn write_all_for(
        dialect: Dialect,
        conditions: &[Condition],
        params: &mut Vec<Value>,
    ) -> Result<String> {
        let mut out = String::new();
        Self::write_all_into(dialect, conditions, &mut out, params)?;
        Ok(out)
    }

    /// [`Condition::write_all_for`] appended to `out`, so
    /// statement rendering builds one string instead of a
    /// filters string copied into the statement. Every
    /// condition renders non-empty, so a non-empty list
    /// always appends something.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] for invalid identifiers.
    pub(crate) fn write_all_into(
        dialect: Dialect,
        conditions: &[Condition],
        out: &mut String,
        params: &mut Vec<Value>,
    ) -> Result<()> {
        for (i, condition) in conditions.iter().enumerate() {
            if i > 0 {
                out.push_str(" AND ");
            }
            condition.write_sql_for(dialect, out, params)?;
        }
        Ok(())
    }
}

impl Condition {
    /// [`Condition::write_all`] with a table-alias qualifier on
    /// every column reference (see
    /// [`Condition::write_sql_qualified`]).
    pub(crate) fn write_all_qualified(
        dialect: Dialect,
        conditions: &[Condition],
        params: &mut Vec<Value>,
        qualifier: &str,
    ) -> Result<String> {
        let mut out = String::new();
        for (i, condition) in conditions.iter().enumerate() {
            if i > 0 {
                out.push_str(" AND ");
            }
            condition.write_sql_qualified(dialect, &mut out, params, Some(qualifier))?;
        }
        Ok(out)
    }
}

/// Renders one `"column" <op> placeholder` comparison. SQLite
/// has no `ILIKE`, so it folds both sides with `LOWER`
/// (ASCII-only folding; documented). `LIKE` itself is
/// case-sensitive there because the SQLite backend sets
/// `case_sensitive_like=ON`, matching Postgres.
fn write_comparison(
    dialect: Dialect,
    out: &mut String,
    params: &mut Vec<Value>,
    qualifier: Option<&str>,
    column: &str,
    op: Op,
    value: &Value,
) -> Result<()> {
    let ilike_sqlite = op == Op::ILike && dialect == Dialect::Sqlite;
    if ilike_sqlite {
        out.push_str("LOWER(");
    }
    write_qualified_column(out, qualifier, column)?;
    if ilike_sqlite {
        out.push(')');
    }
    out.push(' ');
    out.push_str(if ilike_sqlite { "LIKE" } else { op.as_sql() });
    if ilike_sqlite {
        out.push_str(" LOWER(");
    }
    params.push(value.clone());
    if !ilike_sqlite {
        out.push(' ');
    }
    dialect.write_placeholder(out, params.len());
    if ilike_sqlite {
        out.push(')');
    }
    // Explicit escape character (Postgres' default is also
    // backslash) so escaped LIKE helpers and raw patterns share
    // one documented rule.
    if matches!(op, Op::Like | Op::ILike) {
        out.push_str(" ESCAPE '\\'");
    }
    Ok(())
}

/// Writes `"column"` or `"qualifier"."column"`, validating and
/// quoting both identifiers.
fn write_qualified_column(out: &mut String, qualifier: Option<&str>, column: &str) -> Result<()> {
    if let Some(qualifier) = qualifier {
        write_quoted_ident(out, qualifier)?;
        out.push('.');
    }
    write_quoted_ident(out, column)
}

impl std::ops::Not for Condition {
    type Output = Condition;

    fn not(self) -> Condition {
        self.negate()
    }
}

mod order;

#[cfg(test)]
mod tests;

pub use order::{Direction, Order};

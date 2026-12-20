//! Typed filter conditions and ordering.
//!
//! Conditions are built from typed column constants
//! (`User::AGE.gt(18)`) and render to parameterized SQL: values are
//! always bound as `$n` parameters, never interpolated. Identifiers
//! come from model metadata and are quoted after validation.

use std::fmt::Write as _;

use crate::error::{Error, Result};
use crate::sql::quote_ident;
use crate::value::Value;

/// Bound-parameter budget for one statement's `IN` list, safely
/// under Postgres' 65,535 parameter limit (the same budget bulk
/// inserts use). Larger lists are [`Error::InvalidQuery`] at
/// render time instead of a driver/protocol error at execution;
/// chunk the list or use a join against a temp table.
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
    /// `ILIKE` (case-insensitive, Postgres).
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
                out.push_str(&quote_ident(column)?);
                out.push_str(" IS NULL");
                Ok(())
            }
            Self::Comparison {
                column,
                op: Op::Ne,
                value: Value::Null,
            } => {
                out.push_str(&quote_ident(column)?);
                out.push_str(" IS NOT NULL");
                Ok(())
            }
            Self::Comparison { column, op, value } => {
                out.push_str(&quote_ident(column)?);
                out.push(' ');
                out.push_str(op.as_sql());
                params.push(value.clone());
                let _ = write!(out, " ${}", params.len());
                // Explicit escape character (Postgres' default is
                // also backslash) so escaped LIKE helpers and raw
                // patterns share one documented rule.
                if matches!(op, Op::Like | Op::ILike) {
                    out.push_str(" ESCAPE '\\'");
                }
                Ok(())
            }
            Self::IsNull { column, negated } => {
                out.push_str(&quote_ident(column)?);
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
                let has_null = values.iter().any(Value::is_null);
                let bound: Vec<&Value> = values.iter().filter(|v| !v.is_null()).collect();
                if params.len() + bound.len() > MAX_IN_PARAMS {
                    return Err(Error::invalid_query(format!(
                        "in_list of {} values exceeds the {MAX_IN_PARAMS}                          bound-parameter budget; chunk the list",
                        bound.len()
                    )));
                }
                if bound.is_empty() {
                    out.push_str(&quote_ident(column)?);
                    out.push_str(" IS NULL");
                    return Ok(());
                }
                if has_null {
                    out.push('(');
                }
                out.push_str(&quote_ident(column)?);
                out.push_str(" IN (");
                for (i, value) in bound.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    params.push((*value).clone());
                    let _ = write!(out, "${}", params.len());
                }
                out.push(')');
                if has_null {
                    out.push_str(" OR ");
                    out.push_str(&quote_ident(column)?);
                    out.push_str(" IS NULL)");
                }
                Ok(())
            }
            Self::And(left, right) => {
                out.push('(');
                left.write_sql(out, params)?;
                out.push_str(" AND ");
                right.write_sql(out, params)?;
                out.push(')');
                Ok(())
            }
            Self::Or(left, right) => {
                out.push('(');
                left.write_sql(out, params)?;
                out.push_str(" OR ");
                right.write_sql(out, params)?;
                out.push(')');
                Ok(())
            }
            Self::Not(inner) => {
                out.push_str("(NOT ");
                inner.write_sql(out, params)?;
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
        let mut out = String::new();
        for (i, condition) in conditions.iter().enumerate() {
            if i > 0 {
                out.push_str(" AND ");
            }
            condition.write_sql(&mut out, params)?;
        }
        Ok(out)
    }
}

impl std::ops::Not for Condition {
    type Output = Condition;

    fn not(self) -> Condition {
        self.negate()
    }
}

/// Sort direction for an [`Order`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    /// Ascending (`ASC`).
    Asc,
    /// Descending (`DESC`).
    Desc,
}

impl Direction {
    /// SQL spelling of the direction.
    #[must_use]
    pub const fn as_sql(self) -> &'static str {
        match self {
            Self::Asc => "ASC",
            Self::Desc => "DESC",
        }
    }
}

/// One `ORDER BY` term, built from a column constant
/// (`User::CREATED_AT.desc()`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    /// Database column name.
    pub column: &'static str,
    /// Sort direction.
    pub direction: Direction,
}

impl Order {
    /// Renders `"column" ASC|DESC`.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] for an invalid identifier.
    pub fn to_sql(&self) -> Result<String> {
        Ok(format!(
            "{} {}",
            quote_ident(self.column)?,
            self.direction.as_sql()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Error;

    fn cmp(column: &'static str, op: Op, value: Value) -> Condition {
        Condition::Comparison { column, op, value }
    }

    #[test]
    fn renders_comparison_with_bound_param() {
        let mut params = Vec::new();
        let mut out = String::new();
        cmp("age", Op::Gt, Value::I32(18))
            .write_sql(&mut out, &mut params)
            .unwrap();
        assert_eq!(out, "\"age\" > $1");
        assert_eq!(params, vec![Value::I32(18)]);
    }

    #[test]
    fn placeholder_numbering_continues_from_existing_params() {
        let mut params = vec![Value::Text("x".to_owned())];
        let mut out = String::new();
        cmp("age", Op::Eq, Value::I32(1))
            .write_sql(&mut out, &mut params)
            .unwrap();
        assert_eq!(out, "\"age\" = $2");
        assert_eq!(params.len(), 2);
    }

    #[test]
    fn composites_are_parenthesized() {
        let cond = cmp("a", Op::Eq, Value::I64(1))
            .or(cmp("b", Op::Eq, Value::I64(2)))
            .and(
                Condition::IsNull {
                    column: "deleted_at",
                    negated: false,
                }
                .negate(),
            );
        let mut params = Vec::new();
        let mut out = String::new();
        cond.write_sql(&mut out, &mut params).unwrap();
        assert_eq!(
            out,
            "((\"a\" = $1 OR \"b\" = $2) AND (NOT \"deleted_at\" IS NULL))"
        );
        assert_eq!(params.len(), 2);
    }

    #[test]
    fn in_list_and_empty_in() {
        let mut params = Vec::new();
        let mut out = String::new();
        Condition::In {
            column: "id",
            values: vec![Value::I64(1), Value::I64(2), Value::I64(3)],
        }
        .write_sql(&mut out, &mut params)
        .unwrap();
        assert_eq!(out, "\"id\" IN ($1, $2, $3)");

        let mut params = Vec::new();
        let mut out = String::new();
        Condition::In {
            column: "id",
            values: vec![],
        }
        .write_sql(&mut out, &mut params)
        .unwrap();
        assert_eq!(out, "FALSE");
        assert_eq!(params.len(), 0);
    }

    #[test]
    fn null_equality_and_in_list_render_is_null() {
        let mut params = Vec::new();
        let mut out = String::new();
        cmp("nickname", Op::Eq, Value::Null)
            .write_sql(&mut out, &mut params)
            .unwrap();
        assert_eq!(out, "\"nickname\" IS NULL");
        assert_eq!(params.len(), 0);

        let mut out = String::new();
        cmp("nickname", Op::Ne, Value::Null)
            .write_sql(&mut out, &mut params)
            .unwrap();
        assert_eq!(out, "\"nickname\" IS NOT NULL");
        assert_eq!(params.len(), 0);

        let mut params = Vec::new();
        let mut out = String::new();
        Condition::In {
            column: "nickname",
            values: vec![Value::Text("a".to_owned()), Value::Null],
        }
        .write_sql(&mut out, &mut params)
        .unwrap();
        assert_eq!(out, "(\"nickname\" IN ($1) OR \"nickname\" IS NULL)");
        assert_eq!(params, vec![Value::Text("a".to_owned())]);

        let mut params = Vec::new();
        let mut out = String::new();
        Condition::In {
            column: "nickname",
            values: vec![Value::Null, Value::Null],
        }
        .write_sql(&mut out, &mut params)
        .unwrap();
        assert_eq!(out, "\"nickname\" IS NULL");
        assert_eq!(params.len(), 0);
    }

    #[test]
    fn in_list_param_budget_guard() {
        let render = |count: usize, preseeded: usize| {
            let mut params = vec![Value::I64(0); preseeded];
            let mut out = String::new();
            let values = (0..count)
                .map(|i| Value::I64(i64::try_from(i).unwrap()))
                .collect();
            Condition::In {
                column: "id",
                values,
            }
            .write_sql(&mut out, &mut params)
            .map(|()| params.len())
        };
        // Exactly at the budget renders; one over is InvalidQuery.
        assert_eq!(render(MAX_IN_PARAMS, 0).unwrap(), MAX_IN_PARAMS);
        let err = render(MAX_IN_PARAMS + 1, 0).unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
        // Parameters already bound by earlier conditions count.
        assert!(render(MAX_IN_PARAMS, 1).is_err());
        assert_eq!(render(MAX_IN_PARAMS - 1, 1).unwrap(), MAX_IN_PARAMS);
        // NULL entries render as IS NULL and bind nothing.
        let mut params = Vec::new();
        let mut out = String::new();
        Condition::In {
            column: "id",
            values: vec![Value::Null; MAX_IN_PARAMS + 1],
        }
        .write_sql(&mut out, &mut params)
        .unwrap();
        assert_eq!(out, "\"id\" IS NULL");
        assert_eq!(params.len(), 0);
    }

    #[test]
    fn write_all_joins_with_and() {
        let conds = vec![
            cmp("a", Op::Eq, Value::Bool(true)),
            Condition::IsNull {
                column: "b",
                negated: true,
            },
        ];
        let mut params = Vec::new();
        let sql = Condition::write_all(&conds, &mut params).unwrap();
        assert_eq!(sql, "\"a\" = $1 AND \"b\" IS NOT NULL");
        assert_eq!(Condition::write_all(&[], &mut params).unwrap(), "");
    }

    #[test]
    fn invalid_identifier_is_rejected() {
        let mut params = Vec::new();
        let mut out = String::new();
        let err = cmp("a\"; DROP TABLE users; --", Op::Eq, Value::I64(1))
            .write_sql(&mut out, &mut params)
            .unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }));
    }

    #[test]
    fn order_renders() {
        let order = Order {
            column: "created_at",
            direction: Direction::Desc,
        };
        assert_eq!(order.to_sql().unwrap(), "\"created_at\" DESC");
    }
}

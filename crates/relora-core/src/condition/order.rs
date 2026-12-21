//! [`Order`] and [`Direction`]: typed `ORDER BY` terms.

use crate::dialect::Dialect;
use crate::error::Result;
use crate::sql::{quote_ident, write_quoted_ident};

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
        self.to_sql_for(Dialect::Postgres)
    }

    /// Renders for `dialect`. SQLite sorts NULLs first on `ASC`
    /// (Postgres: last), so the SQLite rendering spells out
    /// `NULLS LAST` / `NULLS FIRST` to keep ordering semantics
    /// identical across backends.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] for an invalid identifier.
    pub fn to_sql_for(&self, dialect: Dialect) -> Result<String> {
        let mut out = String::with_capacity(self.column.len() + 16);
        self.write_sql_into(dialect, &mut out)?;
        Ok(out)
    }

    /// [`Order::to_sql_for`] appended to `out` without an
    /// intermediate allocation.
    ///
    /// # Errors
    ///
    /// Returns [`crate::Error::InvalidQuery`] for an invalid identifier.
    pub(crate) fn write_sql_into(&self, dialect: Dialect, out: &mut String) -> Result<()> {
        write_quoted_ident(out, self.column)?;
        out.push(' ');
        out.push_str(self.direction.as_sql());
        out.push_str(null_ordering(dialect, self.direction));
        Ok(())
    }

    /// Renders `"qualifier"."column" ASC|DESC` for join
    /// statements (see [`Condition::write_sql_qualified`]).
    pub(crate) fn to_sql_qualified(self, dialect: Dialect, qualifier: &str) -> Result<String> {
        Ok(format!(
            "{}.{} {}{}",
            quote_ident(qualifier)?,
            quote_ident(self.column)?,
            self.direction.as_sql(),
            null_ordering(dialect, self.direction)
        ))
    }
}

/// Explicit NULL ordering clause matching Postgres defaults, for
/// dialects whose defaults differ (SQLite). Empty on Postgres so
/// its rendering is unchanged.
const fn null_ordering(dialect: Dialect, direction: Direction) -> &'static str {
    match (dialect, direction) {
        (Dialect::Sqlite, Direction::Asc) => " NULLS LAST",
        (Dialect::Sqlite, Direction::Desc) => " NULLS FIRST",
        (Dialect::Postgres, _) => "",
    }
}

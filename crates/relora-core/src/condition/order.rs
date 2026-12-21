//! [`Order`] and [`Direction`]: typed `ORDER BY` terms.

use crate::error::Result;
use crate::sql::quote_ident;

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

    /// Renders `"qualifier"."column" ASC|DESC` for join
    /// statements (see [`Condition::write_sql_qualified`]).
    pub(crate) fn to_sql_qualified(self, qualifier: &str) -> Result<String> {
        Ok(format!(
            "{}.{} {}",
            quote_ident(qualifier)?,
            quote_ident(self.column)?,
            self.direction.as_sql()
        ))
    }
}

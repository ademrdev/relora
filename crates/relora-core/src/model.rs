//! The [`Model`] trait and typed column constants.
//!
//! `#[derive(Model)]` implements `Model` for a plain struct and
//! generates `NewX` / `UpdateX` companion types plus one typed
//! [`Column`] constant per field (`User::EMAIL`). The trait surface
//! is deliberately small and value-based so the query builder and
//! Active Record layers can be built on it without backend types
//! leaking into core.

use std::marker::PhantomData;

use crate::condition::{Condition, Direction, Op, Order};
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::meta::{ColumnMeta, TableMeta};
use crate::relation::RelationMeta;
use crate::value::{IntoValue, Value};

/// A database model: one struct, one table, one primary key.
///
/// Implemented by `#[derive(Model)]`; manual implementation is
/// possible but not the intended path. Exactly one column is the
/// primary key in v1 — composite keys are a compile error in the
/// derive.
pub trait Model: Sized + Send + Sync {
    /// Primary-key field type.
    type Pk;
    /// Generated insert type (`NewX`): excludes generated and
    /// managed columns; defaulted fields are `Option<T>` where
    /// `None` omits the column so the database default applies.
    type New;
    /// Generated partial-update type (`UpdateX`): `Option<T>` for
    /// non-nullable fields (`None` = leave unchanged) and
    /// `Option<Option<T>>` for nullable fields (outer `None` =
    /// unchanged, `Some(None)` = set NULL).
    type Update;

    /// Static table metadata.
    const TABLE: TableMeta;

    /// Declared relations, in declaration order. Empty for models
    /// without relation declarations (the default, so hand-written
    /// implementations need not provide it). The derive also
    /// generates one typed descriptor constant per relation
    /// (`User::POSTS`); this slice is the untyped view of the
    /// same declarations.
    const RELATIONS: &'static [RelationMeta] = &[];

    /// Looks up a declared relation by name (`"posts"`).
    #[must_use]
    fn relation(name: &str) -> Option<&'static RelationMeta> {
        Self::RELATIONS
            .iter()
            .find(|relation| relation.name == name)
    }

    /// All column values in metadata order.
    fn values(&self) -> Vec<Value>;

    /// The column value at `index` in metadata order, or `None`
    /// when out of range. Relation loading uses this to extract
    /// key columns without cloning every column value of every
    /// parent/target row; the derive overrides it to convert
    /// only the requested field. The default falls back to
    /// [`values`](Model::values) for hand-written
    /// implementations.
    fn value_at(&self, index: usize) -> Option<Value> {
        self.values().into_iter().nth(index)
    }

    /// Builds a model from column values in metadata order.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when the count does not match the
    /// metadata or a value's type does not match its field.
    fn from_values(values: Vec<Value>) -> Result<Self>;

    /// The primary-key value.
    fn pk_value(&self) -> Value;

    /// Column values to bind for inserting `new`, in field order.
    /// Omitted (defaulted) fields are absent from the list.
    fn new_values(new: &Self::New) -> Vec<(&'static str, Value)>;

    /// Column values to set for applying `update`, in field order.
    /// Unchanged fields are absent from the list.
    fn update_values(update: &Self::Update) -> Vec<(&'static str, Value)>;

    /// Starts a typed query builder for this model:
    /// `User::query().filter(User::AGE.ge(18)).fetch_all(&db)`.
    ///
    /// Soft-deleted rows are excluded by default; see
    /// [`Query::with_trashed`](crate::Query::with_trashed).
    #[must_use]
    fn query() -> crate::query::Query<Self> {
        crate::query::Query::new()
    }
}

/// Checks a value list's length against table metadata; used by
/// generated `from_values` implementations.
///
/// # Errors
///
/// Returns [`Error::Decode`] on a count mismatch.
pub fn check_value_count(table: &TableMeta, values: &[Value]) -> Result<()> {
    if values.len() == table.columns.len() {
        Ok(())
    } else {
        Err(Error::decode(
            table.name,
            format!(
                "expected {} column values, found {}",
                table.columns.len(),
                values.len()
            ),
        ))
    }
}

/// Coerces one decoded row's values into the shapes `table`'s
/// columns expect (see [`Dialect::coerce_decoded`]), in place:
/// on Postgres coercion is the identity, so the row passes
/// through untouched with no second allocation; on SQLite
/// each value is rewritten in its existing slot. The count is
/// checked first, exactly as callers did before coercing, so
/// error precedence is unchanged. Not public API.
///
/// # Errors
///
/// Returns [`Error::Decode`] on a count mismatch or a value
/// that cannot be its column's type.
#[doc(hidden)]
pub fn coerce_model_values(
    dialect: Dialect,
    table: &TableMeta,
    mut values: Vec<Value>,
) -> Result<Vec<Value>> {
    check_value_count(table, &values)?;
    if dialect == Dialect::Postgres {
        return Ok(values);
    }
    for (value, column) in values.iter_mut().zip(table.columns.iter()) {
        let raw = std::mem::replace(value, Value::Null);
        *value = dialect.coerce_decoded(column, raw)?;
    }
    Ok(values)
}

/// A typed reference to one model column, e.g. `User::AGE`.
///
/// `Column<User, i32>` only accepts `i32` comparison values, so
/// type mismatches are compile errors. Constants are generated by
/// the derive; the type itself is backend-agnostic.
pub struct Column<M, T> {
    meta: ColumnMeta,
    marker: PhantomData<fn() -> (M, T)>,
}

// Manual impls: derived ones would add unwanted `M: Clone` bounds.
impl<M, T> std::fmt::Debug for Column<M, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Column").field("meta", &self.meta).finish()
    }
}
impl<M, T> Clone for Column<M, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<M, T> Copy for Column<M, T> {}

impl<M, T> PartialEq for Column<M, T> {
    fn eq(&self, other: &Self) -> bool {
        self.meta == other.meta
    }
}

impl<M, T> Eq for Column<M, T> {}

impl<M, T> Column<M, T> {
    /// Creates a column constant from metadata. Used by generated
    /// code; `const` so columns can be associated constants.
    #[must_use]
    pub const fn new(meta: ColumnMeta) -> Self {
        Self {
            meta,
            marker: PhantomData,
        }
    }

    /// The column's metadata.
    #[must_use]
    pub const fn meta(&self) -> ColumnMeta {
        self.meta
    }

    /// Database column name.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        self.meta.name
    }

    fn comparison(&self, op: Op, value: Value) -> Condition {
        Condition::Comparison {
            column: self.meta.name,
            op,
            value,
        }
    }

    /// `"column" IS NULL`.
    #[must_use]
    pub fn is_null(&self) -> Condition {
        Condition::IsNull {
            column: self.meta.name,
            negated: false,
        }
    }

    /// `"column" IS NOT NULL`.
    #[must_use]
    pub fn is_not_null(&self) -> Condition {
        Condition::IsNull {
            column: self.meta.name,
            negated: true,
        }
    }

    /// Ascending `ORDER BY` term for this column.
    #[must_use]
    pub const fn asc(&self) -> Order {
        Order {
            column: self.meta.name,
            direction: Direction::Asc,
        }
    }

    /// Descending `ORDER BY` term for this column.
    #[must_use]
    pub const fn desc(&self) -> Order {
        Order {
            column: self.meta.name,
            direction: Direction::Desc,
        }
    }
}

impl<M, T: IntoValue> Column<M, T> {
    /// `"column" = $n`. For nullable columns, `eq(None)` renders
    /// `"column" IS NULL` (plain `= NULL` never matches in SQL).
    pub fn eq(&self, value: T) -> Condition {
        self.comparison(Op::Eq, value.into_value())
    }

    /// `"column" <> $n`. For nullable columns, `ne(None)` renders
    /// `"column" IS NOT NULL`.
    pub fn ne(&self, value: T) -> Condition {
        self.comparison(Op::Ne, value.into_value())
    }

    /// `"column" > $n`.
    pub fn gt(&self, value: T) -> Condition {
        self.comparison(Op::Gt, value.into_value())
    }

    /// `"column" >= $n`.
    pub fn ge(&self, value: T) -> Condition {
        self.comparison(Op::Ge, value.into_value())
    }

    /// `"column" < $n`.
    pub fn lt(&self, value: T) -> Condition {
        self.comparison(Op::Lt, value.into_value())
    }

    /// `"column" <= $n`.
    pub fn le(&self, value: T) -> Condition {
        self.comparison(Op::Le, value.into_value())
    }

    /// `"column" IN ($1, ...)`; an empty list matches nothing.
    /// `None` entries (nullable columns) additionally match NULL
    /// via `OR "column" IS NULL`.
    pub fn in_list(&self, values: impl IntoIterator<Item = T>) -> Condition {
        Condition::In {
            column: self.meta.name,
            values: values.into_iter().map(IntoValue::into_value).collect(),
        }
    }
}

/// Escapes a literal string for use inside a `LIKE` pattern with
/// `ESCAPE '\'`: `\`, `%`, and `_` are backslash-escaped so they
/// match literally instead of acting as wildcards.
#[must_use]
pub fn escape_like_pattern(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Shared `LIKE` helpers for text columns (nullable or not).
macro_rules! like_helpers {
    () => {
        /// `"column" LIKE $n ESCAPE '\'`. The pattern is bound, not
        /// interpolated; `%` and `_` in it act as wildcards and
        /// `\` escapes the next character. For literal text use
        /// `contains` / `starts_with` / `ends_with`, which escape
        /// for you.
        #[must_use]
        pub fn like(&self, pattern: &str) -> Condition {
            self.comparison(Op::Like, Value::Text(pattern.to_owned()))
        }

        /// `"column" ILIKE $n ESCAPE '\'` (case-insensitive).
        #[must_use]
        pub fn ilike(&self, pattern: &str) -> Condition {
            self.comparison(Op::ILike, Value::Text(pattern.to_owned()))
        }

        /// Matches rows whose column contains `text` literally:
        /// `%`, `_`, and `\` in `text` are escaped, so user input
        /// cannot inject wildcards.
        #[must_use]
        pub fn contains(&self, text: &str) -> Condition {
            self.comparison(
                Op::Like,
                Value::Text(format!("%{}%", escape_like_pattern(text))),
            )
        }

        /// Matches rows whose column starts with `text` literally
        /// (wildcards in `text` are escaped).
        #[must_use]
        pub fn starts_with(&self, text: &str) -> Condition {
            self.comparison(
                Op::Like,
                Value::Text(format!("{}%", escape_like_pattern(text))),
            )
        }

        /// Matches rows whose column ends with `text` literally
        /// (wildcards in `text` are escaped).
        #[must_use]
        pub fn ends_with(&self, text: &str) -> Condition {
            self.comparison(
                Op::Like,
                Value::Text(format!("%{}", escape_like_pattern(text))),
            )
        }
    };
}

impl<M> Column<M, String> {
    like_helpers!();
}

impl<M> Column<M, Option<String>> {
    like_helpers!();
}

#[cfg(test)]
mod tests {
    use super::*;

    struct User;
    const AGE: Column<User, i32> = Column::new(ColumnMeta::new("age", "age"));
    const EMAIL: Column<User, String> = Column::new(ColumnMeta::new("email", "email"));

    #[test]
    fn typed_conditions_render() {
        let cond = AGE.gt(18).and(EMAIL.like("%@example.com"));
        let mut params = Vec::new();
        let sql = Condition::write_all(&[cond], &mut params).unwrap();
        assert_eq!(sql, "(\"age\" > $1 AND \"email\" LIKE $2 ESCAPE '\\')");
        assert_eq!(
            params,
            vec![Value::I32(18), Value::Text("%@example.com".to_owned())]
        );
    }

    #[test]
    fn in_list_and_null_checks() {
        let mut params = Vec::new();
        let sql =
            Condition::write_all(&[AGE.in_list(vec![1, 2]), EMAIL.is_not_null()], &mut params)
                .unwrap();
        assert_eq!(sql, "\"age\" IN ($1, $2) AND \"email\" IS NOT NULL");
        assert_eq!(AGE.name(), "age");
        assert_eq!(AGE.desc().direction, Direction::Desc);
    }

    #[test]
    fn column_is_copy_without_model_bounds() {
        let a = AGE;
        let b = a;
        assert_eq!(a, b);
    }

    #[test]
    fn coerce_model_values_postgres_is_identity_sqlite_maps_in_place() {
        use crate::meta::{ColumnFlags, ColumnType, TableMeta};

        const TABLE: TableMeta = TableMeta {
            name: "things",
            columns: &[
                ColumnMeta::with_type("id", "id", ColumnFlags::NONE, ColumnType::I64),
                ColumnMeta::with_type("active", "active", ColumnFlags::NONE, ColumnType::Bool),
                ColumnMeta::with_type("label", "label", ColumnFlags::NONE, ColumnType::Text),
            ],
        };
        // Postgres: identity, even for shapes that do not match
        // the declared types (native decode already typed them;
        // `from_values` is the shape check there).
        let raw = vec![Value::I64(1), Value::I64(1), Value::Null];
        assert_eq!(
            coerce_model_values(Dialect::Postgres, &TABLE, raw.clone()).unwrap(),
            raw
        );
        // SQLite: storage classes map to declared types, NULL
        // passes through.
        assert_eq!(
            coerce_model_values(
                Dialect::Sqlite,
                &TABLE,
                vec![Value::I64(1), Value::I64(1), Value::Null],
            )
            .unwrap(),
            vec![Value::I64(1), Value::Bool(true), Value::Null]
        );
        // SQLite coercion failure is a decode error naming the
        // column, never the value.
        let err = coerce_model_values(
            Dialect::Sqlite,
            &TABLE,
            vec![Value::I64(1), Value::I64(2), Value::Null],
        )
        .unwrap_err();
        assert!(err.to_string().contains("active"), "{err}");
        // Count mismatch errors before any coercion, on both
        // dialects.
        for dialect in [Dialect::Postgres, Dialect::Sqlite] {
            let err = coerce_model_values(dialect, &TABLE, vec![Value::I64(1)]).unwrap_err();
            assert!(err.to_string().contains("expected 3"), "{err}");
        }
    }
}

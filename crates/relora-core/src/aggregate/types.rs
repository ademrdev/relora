//! Aggregate column-type traits ([`Numeric`], [`MinMax`],
//! [`GroupKey`]), their implementations for the supported
//! scalar/nullable/text-enum types, and the result decoders /
//! `HAVING` threshold binders behind them.

use super::AggExpr;
use crate::error::{Error, Result};
use crate::value::{FromValue, IntoValue, TextEnum, Value};

/// A column type that can be summed and averaged: `i16`, `i32`,
/// `i64`, `f32`, `f64`, and `Option<T>` of those. See the
/// module docs for the exact result types. Implemented by
/// Relora for the supported types; the hidden methods are not
/// a stable extension point.
pub trait Numeric {
    /// The `sum` result type (`i64`, `i128`, or `f64`); the
    /// aggregate itself returns `Option<Self::Sum>`.
    type Sum;

    /// SQL shape of `SUM` over `column`. Not public API.
    #[doc(hidden)]
    fn sum_expr(column: &'static str) -> AggExpr;
    /// Decodes a `SUM` result. Not public API.
    #[doc(hidden)]
    fn decode_sum(value: Value, column: &str) -> Result<Option<Self::Sum>>;
    /// Binds a `HAVING` threshold, with an optional Postgres
    /// cast for the placeholder. Not public API.
    #[doc(hidden)]
    fn bind_sum(value: Self::Sum) -> (Value, Option<&'static str>);
}

/// A column type with `min`/`max`: every orderable scalar
/// (`bool`, integers, floats, `String`, `Vec<u8>`, `Uuid`,
/// timestamps/dates/times, JSONB), text enums, and `Option<T>`
/// of those. Array columns are not supported (compile error).
pub trait MinMax {
    /// The `min`/`max` value type; the aggregate returns
    /// `Option<Self::Output>` (`None` on empty/all-NULL input,
    /// including for nullable columns — never
    /// `Option<Option<T>>`).
    type Output;

    /// Decodes a `MIN`/`MAX` result. Not public API.
    #[doc(hidden)]
    fn decode_min_max(value: Value, column: &str) -> Result<Option<Self::Output>>;
    /// Binds a `HAVING` threshold. Not public API.
    #[doc(hidden)]
    fn bind_min_max(value: Self::Output) -> Value;
}

/// A column type usable as a `group_by` key: the [`MinMax`]
/// scalars, text enums, and `Option<T>` of those (NULL keys
/// form their own group, decoded as `None`).
pub trait GroupKey: Sized {
    /// Decodes one group key. Not public API.
    #[doc(hidden)]
    fn decode_key(value: Value, column: &str) -> Result<Self>;
}

macro_rules! numeric_impl {
    ($ty:ty, $sum:ty, $expr:ident, $decode:ident, $bind:ident) => {
        impl Numeric for $ty {
            type Sum = $sum;
            fn sum_expr(column: &'static str) -> AggExpr {
                AggExpr::$expr(column)
            }
            fn decode_sum(value: Value, column: &str) -> Result<Option<$sum>> {
                $decode(value, column)
            }
            fn bind_sum(value: $sum) -> (Value, Option<&'static str>) {
                $bind(value)
            }
        }
    };
}

numeric_impl!(i16, i64, SumInt, decode_sum_i64, bind_i64);
numeric_impl!(i32, i64, SumInt, decode_sum_i64, bind_i64);
numeric_impl!(i64, i128, SumBigInt, decode_sum_i128, bind_i128);
numeric_impl!(f32, f64, SumFloat, decode_f64_opt, bind_f64);
numeric_impl!(f64, f64, SumFloat, decode_f64_opt, bind_f64);

impl<T: Numeric> Numeric for Option<T> {
    type Sum = T::Sum;
    fn sum_expr(column: &'static str) -> AggExpr {
        T::sum_expr(column)
    }
    fn decode_sum(value: Value, column: &str) -> Result<Option<T::Sum>> {
        T::decode_sum(value, column)
    }
    fn bind_sum(value: T::Sum) -> (Value, Option<&'static str>) {
        T::bind_sum(value)
    }
}

macro_rules! scalar_min_max_group_key {
    ($($ty:ty),+ $(,)?) => {$(
        impl MinMax for $ty {
            type Output = $ty;
            fn decode_min_max(value: Value, column: &str) -> Result<Option<$ty>> {
                match value {
                    Value::Null => Ok(None),
                    other => <$ty>::from_value(other, column).map(Some),
                }
            }
            fn bind_min_max(value: $ty) -> Value {
                value.into_value()
            }
        }
        impl GroupKey for $ty {
            fn decode_key(value: Value, column: &str) -> Result<Self> {
                <$ty>::from_value(value, column)
            }
        }
    )+};
}

scalar_min_max_group_key!(
    bool,
    i16,
    i32,
    i64,
    f32,
    f64,
    String,
    Vec<u8>,
    uuid::Uuid,
    jiff::Timestamp,
    jiff::civil::Date,
    jiff::civil::Time,
    serde_json::Value,
);

impl<T: MinMax> MinMax for Option<T> {
    type Output = T::Output;
    fn decode_min_max(value: Value, column: &str) -> Result<Option<T::Output>> {
        T::decode_min_max(value, column)
    }
    fn bind_min_max(value: T::Output) -> Value {
        T::bind_min_max(value)
    }
}

impl<T: GroupKey> GroupKey for Option<T> {
    fn decode_key(value: Value, column: &str) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            other => T::decode_key(other, column).map(Some),
        }
    }
}

/// Text enums aggregate as their stored text: `min`/`max` and
/// group keys decode back into the enum, and `HAVING`
/// thresholds bind the variant's text.
impl<T: TextEnum> MinMax for T {
    type Output = T;
    fn decode_min_max(value: Value, column: &str) -> Result<Option<T>> {
        match value {
            Value::Null => Ok(None),
            Value::Text(text) => T::from_text(&text, column).map(Some),
            other => Err(crate::value::decode_mismatch(column, "text enum", &other)),
        }
    }
    fn bind_min_max(value: T) -> Value {
        Value::Text(value.as_text().to_owned())
    }
}

impl<T: TextEnum> GroupKey for T {
    fn decode_key(value: Value, column: &str) -> Result<Self> {
        crate::value::text_enum_from_value(value, column)
    }
}

/// Decodes a `COUNT` result: `bigint`, never NULL, never
/// negative.
pub(crate) fn decode_count(value: Value, column: &str) -> Result<u64> {
    match value {
        Value::I64(n) => u64::try_from(n).map_err(|_| Error::decode(column, "negative row count")),
        Value::Null => Err(Error::decode(column, "count returned NULL")),
        other => Err(crate::value::decode_mismatch(column, "count (i64)", &other)),
    }
}

/// Decodes `SUM` over `smallint`/`integer` (`bigint` or NULL).
pub(crate) fn decode_sum_i64(value: Value, column: &str) -> Result<Option<i64>> {
    match value {
        Value::Null => Ok(None),
        Value::I64(n) => Ok(Some(n)),
        other => Err(crate::value::decode_mismatch(column, "sum (i64)", &other)),
    }
}

/// Decodes `SUM` over `bigint`: the exact `numeric` sum arrives
/// as text (`::TEXT`) and parses into `i128`.
pub(crate) fn decode_sum_i128(value: Value, column: &str) -> Result<Option<i128>> {
    match value {
        Value::Null => Ok(None),
        Value::Text(text) => text
            .parse::<i128>()
            .map(Some)
            .map_err(|_| Error::decode(column, "sum does not fit i128 (numeric sum out of range)")),
        other => Err(crate::value::decode_mismatch(
            column,
            "sum (numeric text)",
            &other,
        )),
    }
}

/// Decodes an `f64` aggregate (`avg`, float `sum`): `double
/// precision` or NULL.
pub(crate) fn decode_f64_opt(value: Value, column: &str) -> Result<Option<f64>> {
    match value {
        Value::Null => Ok(None),
        Value::F64(n) => Ok(Some(n)),
        other => Err(crate::value::decode_mismatch(column, "f64", &other)),
    }
}

/// Binds a count threshold: `bigint` when it fits, else exact
/// `numeric` text (counts cannot exceed `i64` in Postgres, but
/// a `u64` threshold above it must still compare correctly).
pub(crate) fn bind_count(value: u64) -> (Value, Option<&'static str>) {
    match i64::try_from(value) {
        Ok(n) => (Value::I64(n), None),
        Err(_) => (Value::Text(value.to_string()), Some("NUMERIC")),
    }
}

/// Binds an `i64` sum threshold.
pub(crate) fn bind_i64(value: i64) -> (Value, Option<&'static str>) {
    (Value::I64(value), None)
}

/// Binds an `i128` sum threshold as exact `numeric` text.
pub(crate) fn bind_i128(value: i128) -> (Value, Option<&'static str>) {
    (Value::Text(value.to_string()), Some("NUMERIC"))
}

/// Binds an `f64` threshold (`avg`, float `sum`).
pub(crate) fn bind_f64(value: f64) -> (Value, Option<&'static str>) {
    (Value::F64(value), None)
}

/// `HAVING` binder for `min`/`max` thresholds (no cast: the
/// bound value's type already matches the column).
pub(crate) fn bind_min_max<T: MinMax>(value: T::Output) -> (Value, Option<&'static str>) {
    (T::bind_min_max(value), None)
}

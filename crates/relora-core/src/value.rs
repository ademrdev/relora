//! The runtime value type exchanged between models and backends.
//!
//! [`Value`] is the single currency of the executor boundary: model
//! fields convert into `Value`s for binding, and backend rows decode
//! into `Value`s for model construction. Supported field types:
//! `i16`, `i32`, `i64`, `f32`, `f64`, `bool`, `String`, `Vec<u8>`
//! (bytea), [`Uuid`], [`jiff::Timestamp`] (`TIMESTAMPTZ`),
//! [`jiff::civil::Date`] (`DATE`), [`jiff::civil::Time`] (`TIME`),
//! `serde_json::Value`, `Vec<T>` arrays of those scalars, `Option<T>`
//! for nullable columns, and text enums via [`TextEnum`].
//!
//! Bytes have two distinct shapes: `Vec<u8>` is a single `BYTEA`
//! column, while `Vec<Option<u8>>` is a `BYTEA[]` array whose
//! elements are one-byte `BYTEA` values or NULL. They are not
//! interchangeable; pick by the column type.
//!
//! `Decimal`/`NUMERIC` is deferred to a later phase behind a feature
//! flag; decoding a `NUMERIC` column currently yields
//! [`crate::Error::Decode`]. Timestamps are `TIMESTAMPTZ` only and
//! JSON is `JSONB` only: decoding a naive `TIMESTAMP` or plain
//! `JSON` column yields [`crate::Error::Decode`] explaining the
//! required type, rather than silently assuming UTC or accepting a
//! type whose equality semantics differ. Date/time types come from
//! [jiff](https://docs.rs/jiff), re-exported as `relora::jiff` (and
//! `relora_core::jiff`) so models need no direct jiff dependency
//! unless they want one. Postgres stores timestamps and times at
//! microsecond precision: sub-microsecond nanoseconds in a
//! [`jiff::Timestamp`] or [`jiff::civil::Time`] are truncated
//! (floored) when bound, and Postgres `infinity` / `-infinity`
//! timestamp and date values have no jiff representation, so they
//! are decode errors (with the infinity/out-of-range detail
//! preserved, sanitized). Conversely, jiff timestamps/dates
//! earlier than Postgres can store (4713 BC) are encode errors
//! before anything is sent.
//!
//! `Debug` for `Value` is redacted (variant name and length only) so
//! values can never leak into logs through formatting.

use std::fmt;

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use uuid::Uuid;

use crate::error::{Error, Result};

/// Element type of a Postgres array value.
///
/// Carried explicitly by [`Value::Array`] so empty and all-NULL
/// arrays still bind with the correct Postgres array type
/// (`BIGINT[]`, `UUID[]`, ...) instead of a guessed `TEXT[]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ArrayElementType {
    /// `BOOLEAN[]`.
    Bool,
    /// `SMALLINT[]`.
    I16,
    /// `INTEGER[]`.
    I32,
    /// `BIGINT[]`.
    I64,
    /// `REAL[]`.
    F32,
    /// `DOUBLE PRECISION[]`.
    F64,
    /// `TEXT[]` (also `VARCHAR[]` / text enums).
    Text,
    /// `BYTEA[]`.
    Bytes,
    /// `UUID[]`.
    Uuid,
    /// `TIMESTAMPTZ[]`.
    Timestamp,
    /// `DATE[]`.
    Date,
    /// `TIME[]`.
    Time,
    /// `JSONB[]`.
    Json,
}

impl ArrayElementType {
    /// Short type name for error messages.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bool => "bool",
            Self::I16 => "i16",
            Self::I32 => "i32",
            Self::I64 => "i64",
            Self::F32 => "f32",
            Self::F64 => "f64",
            Self::Text => "text",
            Self::Bytes => "bytes",
            Self::Uuid => "uuid",
            Self::Timestamp => "timestamp",
            Self::Date => "date",
            Self::Time => "time",
            Self::Json => "json",
        }
    }

    /// `true` when a non-NULL `value` is a valid element of an
    /// array with this element type. Nested arrays never match.
    #[must_use]
    pub(crate) fn matches(self, value: &Value) -> bool {
        matches!(
            (self, value),
            (Self::Bool, Value::Bool(_))
                | (Self::I16, Value::I16(_))
                | (Self::I32, Value::I32(_))
                | (Self::I64, Value::I64(_))
                | (Self::F32, Value::F32(_))
                | (Self::F64, Value::F64(_))
                | (Self::Text, Value::Text(_))
                | (Self::Bytes, Value::Bytes(_))
                | (Self::Uuid, Value::Uuid(_))
                | (Self::Timestamp, Value::Timestamp(_))
                | (Self::Date, Value::Date(_))
                | (Self::Time, Value::Time(_))
                | (Self::Json, Value::Json(_))
        )
    }
}

/// A database value: one bound parameter or one decoded column.
///
/// Arrays hold homogeneous scalar elements (possibly `Null` for NULL
/// elements) plus their element type; nested arrays are not
/// supported and are rejected when binding.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub enum Value {
    /// SQL NULL.
    Null,
    /// `BOOLEAN`.
    Bool(bool),
    /// `SMALLINT`.
    I16(i16),
    /// `INTEGER`.
    I32(i32),
    /// `BIGINT`.
    I64(i64),
    /// `REAL`.
    F32(f32),
    /// `DOUBLE PRECISION`.
    F64(f64),
    /// `TEXT` / `VARCHAR` / text enums.
    Text(String),
    /// `BYTEA`.
    Bytes(Vec<u8>),
    /// `UUID`.
    Uuid(Uuid),
    /// `TIMESTAMPTZ` only; naive `TIMESTAMP` is rejected on decode.
    Timestamp(Timestamp),
    /// `DATE`.
    Date(Date),
    /// `TIME`.
    Time(Time),
    /// `JSONB` only; plain `JSON` is rejected on decode.
    Json(serde_json::Value),
    /// A Postgres array of scalar values with a known element
    /// type, so empty/all-NULL arrays bind correctly.
    Array {
        /// Element type of the array.
        element: ArrayElementType,
        /// Elements; `Null` is a NULL element.
        items: Vec<Value>,
    },
}

impl Value {
    /// Builds a typed array value, validating that every non-NULL
    /// element matches `element` and no element is itself an array.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] on a mismatched or nested element.
    /// The message names types only, never values.
    pub fn array(element: ArrayElementType, items: Vec<Value>) -> Result<Self> {
        let value = Self::Array { element, items };
        value.validate_array()?;
        Ok(value)
    }

    /// Validates an array value's elements against its element
    /// type; a no-op for non-array values. Backends call this
    /// before binding so mismatched elements are an
    /// [`Error::Encode`], never silently bound as NULL.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Encode`] for mismatched or nested elements.
    pub fn validate_array(&self) -> Result<()> {
        if let Self::Array { element, items } = self {
            for item in items {
                if item.is_null() {
                    continue;
                }
                if matches!(item, Self::Array { .. }) {
                    return Err(Error::Encode {
                        message: "nested arrays are not supported".to_owned(),
                    });
                }
                if !element.matches(item) {
                    return Err(Error::Encode {
                        message: format!(
                            "array element type mismatch: expected {}, found {}",
                            element.label(),
                            item.type_name()
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    /// Returns `true` for SQL NULL.
    #[must_use]
    pub const fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }

    /// Short type name for error messages; never includes the value.
    #[must_use]
    pub const fn type_name(&self) -> &'static str {
        match self {
            Self::Null => "NULL",
            Self::Bool(_) => "bool",
            Self::I16(_) => "i16",
            Self::I32(_) => "i32",
            Self::I64(_) => "i64",
            Self::F32(_) => "f32",
            Self::F64(_) => "f64",
            Self::Text(_) => "text",
            Self::Bytes(_) => "bytes",
            Self::Uuid(_) => "uuid",
            Self::Timestamp(_) => "timestamp",
            Self::Date(_) => "date",
            Self::Time(_) => "time",
            Self::Json(_) => "json",
            Self::Array { .. } => "array",
        }
    }
}

/// Redacted `Debug`: variant and length only, never contents, so a
/// stray `{:?}` in logging cannot leak sensitive column values.
impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Null => f.write_str("Null"),
            Self::Bool(_) => f.write_str("Bool(<redacted>)"),
            Self::I16(_) => f.write_str("I16(<redacted>)"),
            Self::I32(_) => f.write_str("I32(<redacted>)"),
            Self::I64(_) => f.write_str("I64(<redacted>)"),
            Self::F32(_) => f.write_str("F32(<redacted>)"),
            Self::F64(_) => f.write_str("F64(<redacted>)"),
            Self::Text(s) => write!(f, "Text(<redacted, {} bytes>)", s.len()),
            Self::Bytes(b) => write!(f, "Bytes(<redacted, {} bytes>)", b.len()),
            Self::Uuid(_) => f.write_str("Uuid(<redacted>)"),
            Self::Timestamp(_) => f.write_str("Timestamp(<redacted>)"),
            Self::Date(_) => f.write_str("Date(<redacted>)"),
            Self::Time(_) => f.write_str("Time(<redacted>)"),
            Self::Json(_) => f.write_str("Json(<redacted>)"),
            Self::Array { element, items } => {
                write!(
                    f,
                    "Array(<redacted, {} x {}>)",
                    items.len(),
                    element.label()
                )
            }
        }
    }
}

/// Conversion from a Rust field type into a bindable [`Value`].
///
/// Implemented for all supported scalar types, `Option<T>`,
/// `Vec<T>` arrays (with `Vec<u8>` mapping to bytea), and — via the
/// `TextEnum` derive — text enums.
pub trait IntoValue {
    /// Converts `self` by reference into a [`Value`] (cloning
    /// heap data where needed).
    fn to_value(&self) -> Value;

    /// Converts `self` by value into a [`Value`].
    fn into_value(self) -> Value
    where
        Self: Sized,
    {
        self.to_value()
    }
}

/// Conversion from a decoded [`Value`] into a Rust field type.
pub trait FromValue: Sized {
    /// Converts `value` into `Self`.
    ///
    /// `column` names the source column for error messages; errors
    /// name types only and never include the value.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] when the value's type does not
    /// match `Self`, or is NULL for a non-nullable type.
    fn from_value(value: Value, column: &str) -> Result<Self>;
}

/// An enum stored as `TEXT`, derived with `#[derive(TextEnum)]`.
///
/// Variants map to `snake_case` text by default, overridable per
/// variant with `#[relora(rename = "...")]`.
pub trait TextEnum: Sized {
    /// The stored text for this variant.
    fn as_text(&self) -> &'static str;

    /// Parses stored text back into a variant.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] for unknown text. The message does
    /// not echo the stored text, which is data.
    fn from_text(text: &str, column: &str) -> Result<Self>;
}

/// Element type of a Postgres array column.
///
/// Implemented for the scalar types. `u8` is special: `Vec<u8>` is
/// a single bytea, not an array, so its [`ArrayElement::IS_BYTE`]
/// flag makes the `Vec<T>` conversions produce and consume
/// [`Value::Bytes`]. As an array element (`Vec<Option<u8>>`, a
/// `BYTEA[]`), each `u8` is a one-byte [`Value::Bytes`] element
/// (or NULL for `None`).
pub trait ArrayElement: Sized {
    /// `true` only for `u8` (bytea rather than an array).
    const IS_BYTE: bool = false;

    /// The Postgres element type for `Vec<Self>` arrays. Required
    /// so empty and all-NULL arrays keep their type.
    const ELEMENT_TYPE: ArrayElementType;

    /// Converts one element into a [`Value`].
    fn element_to_value(&self) -> Value;

    /// Converts one element [`Value`] back.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Decode`] on type mismatch or NULL.
    fn element_from_value(value: Value, column: &str) -> Result<Self>;

    /// The byte value, for `u8` elements only.
    fn as_byte(&self) -> Option<u8> {
        None
    }

    /// Builds an element from a byte, for `u8` elements only.
    #[must_use]
    fn from_byte(_byte: u8) -> Option<Self> {
        None
    }
}

macro_rules! scalar_conversions {
    ($($ty:ty => $variant:ident),+ $(,)?) => {$(
        impl IntoValue for $ty {
            fn to_value(&self) -> Value {
                Value::$variant(self.clone())
            }
        }

        impl FromValue for $ty {
            fn from_value(value: Value, column: &str) -> Result<Self> {
                match value {
                    Value::$variant(v) => Ok(v),
                    other => Err(decode_mismatch(column, stringify!($ty), &other)),
                }
            }
        }

        impl ArrayElement for $ty {
            const ELEMENT_TYPE: ArrayElementType = ArrayElementType::$variant;

            fn element_to_value(&self) -> Value {
                self.to_value()
            }

            fn element_from_value(value: Value, column: &str) -> Result<Self> {
                Self::from_value(value, column)
            }
        }
    )+};
}

scalar_conversions! {
    bool => Bool,
    i16 => I16,
    i32 => I32,
    i64 => I64,
    f32 => F32,
    f64 => F64,
    String => Text,
    Uuid => Uuid,
    Timestamp => Timestamp,
    Date => Date,
    Time => Time,
    serde_json::Value => Json,
}

/// Builds a decode-mismatch error naming types only.
pub(crate) fn decode_mismatch(column: &str, expected: &str, actual: &Value) -> Error {
    if actual.is_null() {
        Error::decode(
            column,
            format!("expected {expected}, found NULL (column is nullable; use Option<{expected}>)"),
        )
    } else {
        Error::decode(
            column,
            format!("expected {expected}, found {}", actual.type_name()),
        )
    }
}

impl IntoValue for &str {
    fn to_value(&self) -> Value {
        Value::Text((*self).to_owned())
    }
}

impl IntoValue for &[u8] {
    fn to_value(&self) -> Value {
        Value::Bytes(self.to_vec())
    }
}

impl<T: IntoValue> IntoValue for Option<T> {
    fn to_value(&self) -> Value {
        match self {
            Some(v) => v.to_value(),
            None => Value::Null,
        }
    }
}

impl<T: FromValue> FromValue for Option<T> {
    fn from_value(value: Value, column: &str) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            other => T::from_value(other, column).map(Some),
        }
    }
}

impl<T: ArrayElement> IntoValue for Vec<T> {
    fn to_value(&self) -> Value {
        if T::IS_BYTE {
            Value::Bytes(self.iter().filter_map(ArrayElement::as_byte).collect())
        } else {
            Value::Array {
                element: T::ELEMENT_TYPE,
                items: self.iter().map(ArrayElement::element_to_value).collect(),
            }
        }
    }
}

/// Nullable array elements: `Vec<Option<T>>` maps to a `T[]`
/// column whose elements may be NULL. The element type comes from
/// `T`, so empty and all-NULL vectors keep their type. Note
/// `Vec<Option<u8>>` is a `BYTEA[]` of one-byte `BYTEA` elements
/// (NULL for `None`), unlike `Vec<u8>` which is a single `BYTEA`.
impl<T: ArrayElement> ArrayElement for Option<T> {
    const ELEMENT_TYPE: ArrayElementType = T::ELEMENT_TYPE;

    fn element_to_value(&self) -> Value {
        match self {
            Some(value) => value.element_to_value(),
            None => Value::Null,
        }
    }

    fn element_from_value(value: Value, column: &str) -> Result<Self> {
        match value {
            Value::Null => Ok(None),
            other => T::element_from_value(other, column).map(Some),
        }
    }
}

impl<T: ArrayElement> FromValue for Vec<T> {
    fn from_value(value: Value, column: &str) -> Result<Self> {
        match value {
            Value::Bytes(bytes) if T::IS_BYTE => bytes
                .into_iter()
                .map(|b| {
                    T::from_byte(b).ok_or_else(|| Error::decode(column, "expected bytes element"))
                })
                .collect(),
            Value::Array { element, items } if !T::IS_BYTE => {
                if element != T::ELEMENT_TYPE {
                    return Err(Error::decode(
                        column,
                        format!(
                            "expected {} array, found {} array",
                            T::ELEMENT_TYPE.label(),
                            element.label()
                        ),
                    ));
                }
                items
                    .into_iter()
                    .map(|item| T::element_from_value(item, column))
                    .collect()
            }
            other => Err(decode_mismatch(column, "array/bytes", &other)),
        }
    }
}

impl ArrayElement for u8 {
    const IS_BYTE: bool = true;
    const ELEMENT_TYPE: ArrayElementType = ArrayElementType::Bytes;

    /// One array element of a `BYTEA[]`: a one-byte `BYTEA`.
    /// (`Vec<u8>` itself never reaches here; it is a single
    /// `BYTEA` via `IS_BYTE`.)
    fn element_to_value(&self) -> Value {
        Value::Bytes(vec![*self])
    }

    fn element_from_value(value: Value, column: &str) -> Result<Self> {
        match value {
            Value::Bytes(bytes) => match bytes.as_slice() {
                [byte] => Ok(*byte),
                _ => Err(Error::decode(
                    column,
                    "expected one-byte BYTEA element for u8 array element",
                )),
            },
            other => Err(decode_mismatch(column, "u8 (one-byte BYTEA)", &other)),
        }
    }

    fn as_byte(&self) -> Option<u8> {
        Some(*self)
    }

    fn from_byte(byte: u8) -> Option<Self> {
        Some(byte)
    }
}

/// Converts a text-enum field into a [`Value`]; used by generated
/// model code for `#[relora(text_enum)]` fields.
#[must_use]
pub fn text_enum_to_value<T: TextEnum>(value: &T) -> Value {
    Value::Text(value.as_text().to_owned())
}

/// Converts a decoded [`Value`] into a text-enum field; used by
/// generated model code for `#[relora(text_enum)]` fields.
///
/// # Errors
///
/// Returns [`Error::Decode`] when the value is not text or the text
/// is not a known variant.
pub fn text_enum_from_value<T: TextEnum>(value: Value, column: &str) -> Result<T> {
    match value {
        Value::Text(text) => T::from_text(&text, column),
        other => Err(decode_mismatch(column, "text enum", &other)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scalar_round_trips() {
        assert_eq!(42_i64.to_value(), Value::I64(42));
        assert_eq!(i64::from_value(Value::I64(42), "id").unwrap(), 42);
        assert_eq!("hi".to_value(), Value::Text("hi".to_owned()));
        assert_eq!(
            String::from_value(Value::Text("hi".to_owned()), "name").unwrap(),
            "hi"
        );
        assert_eq!(true.to_value(), Value::Bool(true));
        let id = Uuid::from_u128(7);
        assert_eq!(Uuid::from_value(id.to_value(), "id").unwrap(), id);
        let json = serde_json::json!({"a": 1});
        assert_eq!(
            serde_json::Value::from_value(json.to_value(), "meta").unwrap(),
            json
        );
    }

    #[test]
    fn option_and_null() {
        assert_eq!(Option::<i32>::None.to_value(), Value::Null);
        assert_eq!(Some(3_i32).to_value(), Value::I32(3));
        assert_eq!(Option::<i32>::from_value(Value::Null, "n").unwrap(), None);
        assert_eq!(
            Option::<i32>::from_value(Value::I32(3), "n").unwrap(),
            Some(3)
        );
        let err = i32::from_value(Value::Null, "n").unwrap_err();
        assert!(err.to_string().contains("nullable"), "{err}");
    }

    #[test]
    fn bytes_are_not_an_array() {
        let bytes = vec![1_u8, 2, 255];
        assert_eq!(bytes.to_value(), Value::Bytes(vec![1, 2, 255]));
        assert_eq!(
            Vec::<u8>::from_value(Value::Bytes(vec![9, 8]), "blob").unwrap(),
            vec![9, 8]
        );
        assert!(
            Vec::<u8>::from_value(
                Value::array(ArrayElementType::I16, vec![Value::I16(1)]).unwrap(),
                "blob"
            )
            .is_err()
        );
    }

    #[test]
    fn arrays_round_trip() {
        let tags = vec!["a".to_owned(), "b".to_owned()];
        assert_eq!(
            tags.to_value(),
            Value::Array {
                element: ArrayElementType::Text,
                items: vec![Value::Text("a".to_owned()), Value::Text("b".to_owned())],
            }
        );
        assert_eq!(
            Vec::<String>::from_value(tags.to_value(), "tags").unwrap(),
            tags
        );
        let nums = vec![1_i64, 2];
        assert_eq!(Vec::<i64>::from_value(nums.to_value(), "n").unwrap(), nums);
        // Empty arrays keep their element type both ways.
        assert_eq!(
            Vec::<i64>::new().to_value(),
            Value::Array {
                element: ArrayElementType::I64,
                items: vec![],
            }
        );
        assert_eq!(
            Vec::<i64>::from_value(Value::array(ArrayElementType::I64, vec![]).unwrap(), "n")
                .unwrap(),
            Vec::<i64>::new()
        );
        // A typed empty array of the wrong element type is an error.
        assert!(
            Vec::<i64>::from_value(Value::array(ArrayElementType::Text, vec![]).unwrap(), "n")
                .is_err()
        );
        // NULL element into non-nullable element type is an error.
        assert!(
            Vec::<i64>::from_value(
                Value::array(ArrayElementType::I64, vec![Value::Null]).unwrap(),
                "n"
            )
            .is_err()
        );
        // Nullable elements round-trip, including all-NULL.
        let sparse: Vec<Option<i64>> = vec![Some(1), None, None];
        assert_eq!(
            Vec::<Option<i64>>::from_value(sparse.to_value(), "n").unwrap(),
            sparse
        );
        let all_null: Vec<Option<Uuid>> = vec![None, None];
        assert_eq!(
            all_null.to_value(),
            Value::Array {
                element: ArrayElementType::Uuid,
                items: vec![Value::Null, Value::Null],
            }
        );
    }

    #[test]
    fn vec_option_u8_is_bytea_array_not_bytea() {
        // Vec<u8> is one BYTEA; Vec<Option<u8>> is BYTEA[] with
        // one-byte BYTEA / NULL elements.
        let sparse: Vec<Option<u8>> = vec![Some(1), None, Some(255)];
        let value = sparse.to_value();
        assert_eq!(
            value,
            Value::Array {
                element: ArrayElementType::Bytes,
                items: vec![Value::Bytes(vec![1]), Value::Null, Value::Bytes(vec![255])],
            }
        );
        value.validate_array().unwrap();
        assert_eq!(
            Vec::<Option<u8>>::from_value(value, "chunks").unwrap(),
            sparse
        );
        // Empty and all-NULL keep the BYTEA[] element type.
        assert_eq!(
            Vec::<Option<u8>>::new().to_value(),
            Value::Array {
                element: ArrayElementType::Bytes,
                items: vec![],
            }
        );
        let all_null: Vec<Option<u8>> = vec![None, None];
        assert_eq!(
            Vec::<Option<u8>>::from_value(all_null.to_value(), "chunks").unwrap(),
            all_null
        );
        // A multi-byte element is not a u8.
        assert!(
            Vec::<Option<u8>>::from_value(
                Value::array(ArrayElementType::Bytes, vec![Value::Bytes(vec![1, 2])]).unwrap(),
                "chunks"
            )
            .is_err()
        );
        // And a BYTEA[] does not decode as a single BYTEA (or the
        // reverse).
        assert!(Vec::<u8>::from_value(sparse.to_value(), "blob").is_err());
        assert!(Vec::<Option<u8>>::from_value(Value::Bytes(vec![1]), "chunks").is_err());
    }

    #[test]
    fn mismatched_and_nested_array_elements_are_encode_errors() {
        // Mixed element types are rejected, never bound as NULL.
        let err = Value::array(
            ArrayElementType::I64,
            vec![Value::I64(1), Value::Text("secret".to_owned())],
        )
        .unwrap_err();
        assert!(matches!(err, Error::Encode { .. }), "{err:?}");
        assert!(!err.to_string().contains("secret"), "{err}");
        // Nested arrays are rejected.
        let inner = Value::array(ArrayElementType::I64, vec![Value::I64(1)]).unwrap();
        assert!(Value::array(ArrayElementType::I64, vec![inner]).is_err());
        // A hand-built mismatched array fails validation too.
        let bad = Value::Array {
            element: ArrayElementType::Uuid,
            items: vec![Value::I64(1)],
        };
        assert!(matches!(bad.validate_array(), Err(Error::Encode { .. })));
    }

    #[test]
    fn debug_is_redacted() {
        let secret = Value::Text("hunter2-secret".to_owned());
        let debug = format!("{secret:?}");
        assert!(!debug.contains("hunter2"), "{debug}");
        assert!(debug.contains("redacted"), "{debug}");
        assert!(!format!("{:?}", Value::I64(123_456)).contains("123456"));
    }

    #[test]
    fn mismatch_names_types_not_values() {
        let err = i64::from_value(Value::Text("secret".to_owned()), "age").unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("age") && msg.contains("i64") && msg.contains("text"),
            "{msg}"
        );
        assert!(!msg.contains("secret"), "{msg}");
    }

    #[test]
    fn temporal_round_trips() {
        // Timestamp: instant with nanosecond precision, pre-epoch
        // included; arrays keep the element type.
        let ts = Timestamp::new(1_700_000_000, 123_456_789).unwrap();
        assert_eq!(ts.to_value(), Value::Timestamp(ts));
        assert_eq!(
            Timestamp::from_value(Value::Timestamp(ts), "at").unwrap(),
            ts
        );
        let before_epoch = Timestamp::new(-1, -500_000_000).unwrap();
        assert_eq!(
            Timestamp::from_value(before_epoch.to_value(), "at").unwrap(),
            before_epoch
        );
        let stamps = vec![Some(ts), None];
        assert_eq!(
            stamps.to_value(),
            Value::Array {
                element: ArrayElementType::Timestamp,
                items: vec![Value::Timestamp(ts), Value::Null],
            }
        );
        assert_eq!(
            Vec::<Option<Timestamp>>::from_value(stamps.to_value(), "at").unwrap(),
            stamps
        );
        // Civil date/time: leap day and end-of-day nanoseconds.
        let date = Date::new(2024, 2, 29).unwrap();
        assert_eq!(Date::from_value(date.to_value(), "d").unwrap(), date);
        assert_eq!(
            Vec::<Date>::from_value(vec![date].to_value(), "d").unwrap(),
            vec![date]
        );
        let time = Time::new(23, 59, 59, 999_999_999).unwrap();
        assert_eq!(Time::from_value(time.to_value(), "t").unwrap(), time);
        // Mismatches name the jiff type, never the value.
        let err = Timestamp::from_value(Value::Date(date), "at").unwrap_err();
        assert!(err.to_string().contains("Timestamp"), "{err}");
        assert!(!err.to_string().contains("2024"), "{err}");
    }
}

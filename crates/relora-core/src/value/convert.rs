//! `IntoValue`/`FromValue`/`ArrayElement` conversions for the
//! built-in field types, plus text-enum conversion helpers.

use super::{ArrayElement, ArrayElementType, FromValue, IntoValue, TextEnum, Value};
use crate::error::{Error, Result};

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

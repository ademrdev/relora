//! Property-based tests for `Value` conversions (spec 0001 PR 7).
//!
//! Invariants: every supported field type round-trips
//! `T -> Value -> T` (floats bit-exactly, NaN included — the
//! conversion layer does not reject non-finite values, only
//! cursor keys do); `Option`/`Vec` shapes round-trip including
//! empty and all-NULL arrays; a conversion that cannot succeed
//! returns [`Error::Decode`]/[`Error::Encode`], never panics, and
//! never echoes the offending value (ADR 0002); array validation
//! accepts exactly the homogeneous shapes.

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use proptest::prelude::*;
use uuid::Uuid;

use super::super::{
    ArrayElementType, FromValue, IntoValue, TextEnum, Value, text_enum_from_value,
    text_enum_to_value,
};
use crate::error::{Error, Result};

fn bounded_text(max_chars: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(any::<char>(), 0..=max_chars)
        .prop_map(|chars| chars.into_iter().collect())
}

fn timestamp() -> impl Strategy<Value = Timestamp> {
    (-62_167_219_200_i64..=253_402_300_799, 0_u32..1_000_000_000).prop_map(|(secs, nanos)| {
        Timestamp::from_nanosecond(i128::from(secs) * 1_000_000_000 + i128::from(nanos)).unwrap()
    })
}

fn date() -> impl Strategy<Value = Date> {
    (-9999_i16..=9999, 1_i8..=12, 1_i8..=28)
        .prop_map(|(year, month, day)| Date::new(year, month, day).unwrap())
}

fn time() -> impl Strategy<Value = Time> {
    (0_i8..24, 0_i8..60, 0_i8..60, 0_i32..1_000_000_000)
        .prop_map(|(h, m, s, ns)| Time::new(h, m, s, ns).unwrap())
}

fn json_leaf() -> impl Strategy<Value = serde_json::Value> {
    prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::Bool),
        any::<i64>().prop_map(serde_json::Value::from),
        bounded_text(12).prop_map(serde_json::Value::String),
    ]
}

/// A scalar (non-array) value of any shape, NULL and non-finite
/// floats included: conversion must cope with all of them.
fn scalar_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i16>().prop_map(Value::I16),
        any::<i32>().prop_map(Value::I32),
        any::<i64>().prop_map(Value::I64),
        any::<f32>().prop_map(Value::F32),
        any::<f64>().prop_map(Value::F64),
        bounded_text(16).prop_map(Value::Text),
        proptest::collection::vec(any::<u8>(), 0..16).prop_map(Value::Bytes),
        any::<u128>().prop_map(|bits| Value::Uuid(Uuid::from_u128(bits))),
        timestamp().prop_map(Value::Timestamp),
        date().prop_map(Value::Date),
        time().prop_map(Value::Time),
        json_leaf().prop_map(Value::Json),
    ]
}

fn element_type() -> impl Strategy<Value = ArrayElementType> {
    proptest::sample::select(vec![
        ArrayElementType::Bool,
        ArrayElementType::I16,
        ArrayElementType::I32,
        ArrayElementType::I64,
        ArrayElementType::F32,
        ArrayElementType::F64,
        ArrayElementType::Text,
        ArrayElementType::Bytes,
        ArrayElementType::Uuid,
        ArrayElementType::Timestamp,
        ArrayElementType::Date,
        ArrayElementType::Time,
        ArrayElementType::Json,
    ])
}

/// Any value at all, including hand-built arrays whose elements
/// may mismatch their declared element type or nest.
fn any_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        scalar_value(),
        (
            element_type(),
            proptest::collection::vec(
                prop_oneof![
                    scalar_value(),
                    Just(Value::Array {
                        element: ArrayElementType::I64,
                        items: vec![Value::I64(1)],
                    }),
                ],
                0..5,
            ),
        )
            .prop_map(|(element, items)| Value::Array { element, items }),
    ]
}

/// Independent restatement of the homogeneity rule, used as the
/// oracle for array validation.
fn element_matches(element: ArrayElementType, value: &Value) -> bool {
    matches!(
        (element, value),
        (ArrayElementType::Bool, Value::Bool(_))
            | (ArrayElementType::I16, Value::I16(_))
            | (ArrayElementType::I32, Value::I32(_))
            | (ArrayElementType::I64, Value::I64(_))
            | (ArrayElementType::F32, Value::F32(_))
            | (ArrayElementType::F64, Value::F64(_))
            | (ArrayElementType::Text, Value::Text(_))
            | (ArrayElementType::Bytes, Value::Bytes(_))
            | (ArrayElementType::Uuid, Value::Uuid(_))
            | (ArrayElementType::Timestamp, Value::Timestamp(_))
            | (ArrayElementType::Date, Value::Date(_))
            | (ArrayElementType::Time, Value::Time(_))
            | (ArrayElementType::Json, Value::Json(_))
    )
}

#[derive(Debug, Clone, PartialEq)]
enum Status {
    Active,
    Paused,
}

impl TextEnum for Status {
    fn as_text(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
        }
    }

    fn from_text(text: &str, column: &str) -> Result<Self> {
        match text {
            "active" => Ok(Self::Active),
            "paused" => Ok(Self::Paused),
            _ => Err(Error::decode(column, "unknown text enum variant")),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_scalar_into_value_variant_and_float_bits(
        case in prop_oneof![
            any::<bool>().prop_map(|v| (v.to_value(), Value::Bool(v))),
            any::<i16>().prop_map(|v| (v.to_value(), Value::I16(v))),
            any::<i32>().prop_map(|v| (v.to_value(), Value::I32(v))),
            any::<i64>().prop_map(|v| (v.to_value(), Value::I64(v))),
            bounded_text(32).prop_map(|v| (v.to_value(), Value::Text(v))),
            any::<u128>().prop_map(|bits| {
                let v = Uuid::from_u128(bits);
                (v.to_value(), Value::Uuid(v))
            }),
            timestamp().prop_map(|v| (v.to_value(), Value::Timestamp(v))),
            date().prop_map(|v| (v.to_value(), Value::Date(v))),
            time().prop_map(|v| (v.to_value(), Value::Time(v))),
            json_leaf().prop_map(|v| (v.to_value(), Value::Json(v))),
        ],
        f32_bits in any::<u32>(),
        f64_bits in any::<u64>(),
    ) {
        // IntoValue produces exactly the matching variant...
        prop_assert_eq!(&case.0, &case.1);
        // ...and floats round-trip bit-exactly, NaN payloads and
        // signed zero included.
        let f32_value = f32::from_bits(f32_bits);
        prop_assert_eq!(
            f32::from_value(f32_value.to_value(), "f").unwrap().to_bits(),
            f32_bits
        );
        let f64_value = f64::from_bits(f64_bits);
        prop_assert_eq!(
            f64::from_value(f64_value.to_value(), "f").unwrap().to_bits(),
            f64_bits
        );
    }

    #[test]
    fn prop_typed_scalar_from_value_round_trip(
        bool_value in any::<bool>(),
        i16_value in any::<i16>(),
        i32_value in any::<i32>(),
        i64_value in any::<i64>(),
        text_value in bounded_text(32),
        uuid_bits in any::<u128>(),
        timestamp_value in timestamp(),
        date_value in date(),
        time_value in time(),
        json_value in json_leaf(),
    ) {
        prop_assert_eq!(bool::from_value(bool_value.to_value(), "c").unwrap(), bool_value);
        prop_assert_eq!(i16::from_value(i16_value.to_value(), "c").unwrap(), i16_value);
        prop_assert_eq!(i32::from_value(i32_value.to_value(), "c").unwrap(), i32_value);
        prop_assert_eq!(i64::from_value(i64_value.to_value(), "c").unwrap(), i64_value);
        prop_assert_eq!(
            String::from_value(text_value.to_value(), "c").unwrap(),
            text_value
        );
        let uuid_value = Uuid::from_u128(uuid_bits);
        prop_assert_eq!(Uuid::from_value(uuid_value.to_value(), "c").unwrap(), uuid_value);
        prop_assert_eq!(
            Timestamp::from_value(timestamp_value.to_value(), "c").unwrap(),
            timestamp_value
        );
        prop_assert_eq!(Date::from_value(date_value.to_value(), "c").unwrap(), date_value);
        prop_assert_eq!(Time::from_value(time_value.to_value(), "c").unwrap(), time_value);
        prop_assert_eq!(
            serde_json::Value::from_value(json_value.to_value(), "c").unwrap(),
            json_value
        );
    }

    #[test]
    fn prop_option_round_trip(
        number in proptest::option::of(any::<i64>()),
        text in proptest::option::of(bounded_text(16)),
        bytes in proptest::option::of(proptest::collection::vec(any::<u8>(), 0..16)),
    ) {
        prop_assert_eq!(
            Option::<i64>::from_value(number.to_value(), "c").unwrap(),
            number
        );
        prop_assert_eq!(
            Option::<String>::from_value(text.to_value(), "c").unwrap(),
            text
        );
        prop_assert_eq!(
            Option::<Vec<u8>>::from_value(bytes.to_value(), "c").unwrap(),
            bytes
        );
        // None is NULL and NULL is None, for every element type.
        prop_assert_eq!(Option::<i64>::None.to_value(), Value::Null);
    }

    #[test]
    fn prop_vec_round_trip(
        numbers in proptest::collection::vec(any::<i64>(), 0..8),
        sparse_text in proptest::collection::vec(
            proptest::option::of(bounded_text(8)),
            0..8,
        ),
        bytes in proptest::collection::vec(any::<u8>(), 0..32),
        sparse_bytes in proptest::collection::vec(
            proptest::option::of(any::<u8>()),
            0..8,
        ),
    ) {
        // Vec<u8> is one BYTEA; Vec<Option<u8>> is BYTEA[].
        prop_assert_eq!(bytes.to_value(), Value::Bytes(bytes.clone()));
        prop_assert_eq!(Vec::<u8>::from_value(bytes.to_value(), "c").unwrap(), bytes);
        for value in [numbers.to_value(), sparse_text.to_value(), sparse_bytes.to_value()] {
            prop_assert!(value.validate_array().is_ok(), "{value:?}");
        }
        prop_assert_eq!(
            Vec::<i64>::from_value(numbers.to_value(), "c").unwrap(),
            numbers
        );
        prop_assert_eq!(
            Vec::<Option<String>>::from_value(sparse_text.to_value(), "c").unwrap(),
            sparse_text
        );
        prop_assert_eq!(
            Vec::<Option<u8>>::from_value(sparse_bytes.to_value(), "c").unwrap(),
            sparse_bytes
        );
    }

    #[test]
    fn prop_from_value_mismatch_is_decode_error_never_panic(value in any_value()) {
        // Each conversion succeeds exactly on its own shape and
        // otherwise fails as Error::Decode.
        match i64::from_value(value.clone(), "c") {
            Ok(decoded) => prop_assert_eq!(&value, &Value::I64(decoded)),
            Err(error) => {
                prop_assert!(!matches!(value, Value::I64(_)));
                prop_assert!(matches!(error, Error::Decode { .. }), "{error:?}");
            }
        }
        match String::from_value(value.clone(), "c") {
            Ok(decoded) => prop_assert_eq!(&value, &Value::Text(decoded)),
            Err(error) => {
                prop_assert!(!matches!(value, Value::Text(_)));
                prop_assert!(matches!(error, Error::Decode { .. }), "{error:?}");
            }
        }
        match Option::<i64>::from_value(value.clone(), "c") {
            Ok(decoded) => prop_assert_eq!(
                &value,
                &decoded.map_or(Value::Null, Value::I64)
            ),
            Err(error) => {
                prop_assert!(!matches!(value, Value::Null | Value::I64(_)));
                prop_assert!(matches!(error, Error::Decode { .. }), "{error:?}");
            }
        }
        match Vec::<u8>::from_value(value.clone(), "c") {
            Ok(decoded) => prop_assert_eq!(&value, &Value::Bytes(decoded)),
            Err(error) => {
                prop_assert!(!matches!(value, Value::Bytes(_)));
                prop_assert!(matches!(error, Error::Decode { .. }), "{error:?}");
            }
        }
        let vec_i64_shape = matches!(
            &value,
            Value::Array { element: ArrayElementType::I64, items }
                if items.iter().all(|item| matches!(item, Value::I64(_)))
        );
        match Vec::<i64>::from_value(value, "c") {
            Ok(_) => prop_assert!(vec_i64_shape),
            Err(error) => {
                prop_assert!(!vec_i64_shape);
                prop_assert!(matches!(error, Error::Decode { .. }), "{error:?}");
            }
        }
    }

    #[test]
    fn prop_conversion_errors_never_echo_the_value(
        suffix in proptest::collection::vec(
            proptest::sample::select(vec!['a', 'b', 'c', 'x', 'y', 'z', '0', '1']),
            4..16,
        ),
    ) {
        let secret: String = format!("secret-{}", suffix.into_iter().collect::<String>());
        let decode_error = i64::from_value(Value::Text(secret.clone()), "age").unwrap_err();
        prop_assert!(!decode_error.to_string().contains(&secret), "{decode_error}");
        let encode_error =
            Value::array(ArrayElementType::I64, vec![Value::Text(secret.clone())]).unwrap_err();
        prop_assert!(!encode_error.to_string().contains(&secret), "{encode_error}");
        let enum_error =
            text_enum_from_value::<Status>(Value::Text(secret.clone()), "status").unwrap_err();
        prop_assert!(!enum_error.to_string().contains(&secret), "{enum_error}");
    }

    #[test]
    fn prop_array_validation_accepts_exactly_homogeneous_shapes(
        element in element_type(),
        items in proptest::collection::vec(
            prop_oneof![
                scalar_value(),
                Just(Value::Array {
                    element: ArrayElementType::I64,
                    items: vec![Value::I64(1)],
                }),
            ],
            0..6,
        ),
    ) {
        let expected_ok = items
            .iter()
            .all(|item| item.is_null() || element_matches(element, item));
        match Value::array(element, items.clone()) {
            Ok(value) => {
                prop_assert!(expected_ok);
                prop_assert!(value.validate_array().is_ok());
            }
            Err(error) => {
                prop_assert!(!expected_ok);
                prop_assert!(matches!(error, Error::Encode { .. }), "{error:?}");
            }
        }
        // A hand-built array is judged by the same rule.
        let hand_built = Value::Array { element, items };
        prop_assert_eq!(hand_built.validate_array().is_ok(), expected_ok);
    }

    #[test]
    fn prop_text_enum_round_trip_and_unknown_text_is_decode_error(
        status in prop_oneof![Just(Status::Active), Just(Status::Paused)],
        text in bounded_text(16),
    ) {
        prop_assert_eq!(
            text_enum_from_value::<Status>(text_enum_to_value(&status), "status").unwrap(),
            status
        );
        match text_enum_from_value::<Status>(Value::Text(text.clone()), "status") {
            Ok(decoded) => prop_assert_eq!(decoded.as_text(), text.as_str()),
            Err(error) => {
                prop_assert!(text != "active" && text != "paused");
                prop_assert!(matches!(error, Error::Decode { .. }), "{error:?}");
            }
        }
    }
}

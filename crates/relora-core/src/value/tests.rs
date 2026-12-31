use super::*;

mod property;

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
        Vec::<i64>::from_value(Value::array(ArrayElementType::I64, vec![]).unwrap(), "n").unwrap(),
        Vec::<i64>::new()
    );
    // A typed empty array of the wrong element type is an error.
    assert!(
        Vec::<i64>::from_value(Value::array(ArrayElementType::Text, vec![]).unwrap(), "n").is_err()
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
    let value = Value::Text("hunter2".to_owned());
    let debug = format!("{value:?}");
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

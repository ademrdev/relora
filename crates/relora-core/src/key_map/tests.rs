//! Canonical-key unit tests.

use super::*;
use jiff::Timestamp;
use jiff::civil::Time;

fn key(value: &Value) -> CanonicalKey {
    CanonicalKey::new(value, ColumnType::Unknown, ColumnType::Unknown)
}

fn key_for(value: &Value, parent: ColumnType, target: ColumnType) -> CanonicalKey {
    CanonicalKey::new(value, parent, target)
}

#[test]
fn int_and_float_keys_compare_numerically() {
    for int in [Value::I16(1), Value::I32(1), Value::I64(1)] {
        assert_eq!(key(&int), key(&Value::F32(1.0)));
        assert_eq!(key(&int), key(&Value::F64(1.0)));
    }
    assert_eq!(key(&Value::F64(-0.0)), key(&Value::I64(0)));
    assert_eq!(key(&Value::F32(f32::NAN)), key(&Value::F64(f64::NAN)));
    assert_eq!(
        key(&Value::F64(f64::INFINITY)),
        key(&Value::F32(f32::INFINITY))
    );
    assert_ne!(key(&Value::I64(1)), key(&Value::F64(1.5)));
    assert_ne!(key(&Value::I64(1)), key(&Value::Text("1".to_owned())));
    assert_ne!(key(&Value::Bool(true)), key(&Value::I64(1)));
    // Exactness beyond f64 integer precision is preserved
    // in the exact context.
    assert_ne!(
        key(&Value::I64(9_007_199_254_740_993)),
        key(&Value::F64(9_007_199_254_740_992.0))
    );
    assert_eq!(
        key(&Value::I64(9_007_199_254_740_992)),
        key(&Value::F64(9_007_199_254_740_992.0))
    );
    // Subnormal and fractional floats decompose exactly.
    assert_eq!(key(&Value::F64(0.5)), key(&Value::F32(0.5)));
    assert_ne!(key(&Value::F64(f64::MIN_POSITIVE)), key(&Value::I64(0)));
}

#[test]
fn float_pair_context_mirrors_postgres_conversion() {
    // Postgres compares any float against an integer in
    // float8: the integer converts to f64, never to f32.
    // FLOAT8 target: parent i64 2^53+1 converts to f64
    // 2^53, as Postgres compares it, and groups with the
    // fetched float key.
    let parent = Value::I64(9_007_199_254_740_993);
    let fetched = Value::F64(9_007_199_254_740_992.0);
    assert_eq!(
        key_for(&parent, ColumnType::I64, ColumnType::F64),
        key_for(&fetched, ColumnType::I64, ColumnType::F64)
    );
    // FLOAT4 target: i32/i64 parent keys stay exact through
    // the f64 conversion, so 16777217 does NOT match the
    // fetched f32 16777216 (Postgres: 16777217::int8 =
    // 16777216::float4 is false), and the two integer parents
    // stay distinct instead of merging.
    let fetched = Value::F32(16_777_216.0);
    for parent in [Value::I32(16_777_217), Value::I64(16_777_217)] {
        let parent_ty = match parent {
            Value::I32(_) => ColumnType::I32,
            _ => ColumnType::I64,
        };
        assert_ne!(
            key_for(&parent, parent_ty, ColumnType::F32),
            key_for(&fetched, parent_ty, ColumnType::F32)
        );
    }
    assert_ne!(
        key_for(&Value::I32(16_777_216), ColumnType::I32, ColumnType::F32),
        key_for(&Value::I32(16_777_217), ColumnType::I32, ColumnType::F32)
    );
    assert_eq!(
        key_for(&Value::I64(16_777_216), ColumnType::I64, ColumnType::F32),
        key_for(&fetched, ColumnType::I64, ColumnType::F32)
    );
    // Only i64 beyond 2^53 rounds against a FLOAT4 target,
    // through the same f64 conversion.
    assert_eq!(
        key_for(
            &Value::I64(9_007_199_254_740_993),
            ColumnType::I64,
            ColumnType::F32
        ),
        key_for(
            &Value::F32(9_007_199_254_740_992.0),
            ColumnType::I64,
            ColumnType::F32
        )
    );
    // An f64 parent key against FLOAT4 stays exact:
    // 16777217.0 does not equal the f32 16777216.
    assert_ne!(
        key_for(&Value::F64(16_777_217.0), ColumnType::F64, ColumnType::F32),
        key_for(&fetched, ColumnType::F64, ColumnType::F32)
    );
    assert_eq!(
        key_for(&Value::F64(16_777_216.0), ColumnType::F64, ColumnType::F32),
        key_for(&fetched, ColumnType::F64, ColumnType::F32)
    );
    // Reverse direction, float parent against integer
    // target: Postgres still compares in float8, so an f32
    // (or f64) parent key of 2^53 groups with a fetched i64
    // key of 2^53+1, while distinct i64 parents against an
    // i64 target stay distinct.
    let fetched = Value::I64(9_007_199_254_740_993);
    assert_eq!(
        key_for(
            &Value::F32(9_007_199_254_740_992.0),
            ColumnType::F32,
            ColumnType::I64
        ),
        key_for(&fetched, ColumnType::F32, ColumnType::I64)
    );
    assert_eq!(
        key_for(
            &Value::F64(9_007_199_254_740_992.0),
            ColumnType::F64,
            ColumnType::I64
        ),
        key_for(&fetched, ColumnType::F64, ColumnType::I64)
    );
    assert_ne!(
        key_for(&Value::F32(16_777_216.0), ColumnType::F32, ColumnType::I32),
        key_for(&Value::I32(16_777_217), ColumnType::F32, ColumnType::I32)
    );
    assert_ne!(
        key_for(
            &Value::I64(9_007_199_254_740_992),
            ColumnType::I64,
            ColumnType::I64
        ),
        key_for(&fetched, ColumnType::I64, ColumnType::I64)
    );
}

#[test]
fn temporal_keys_floor_to_microseconds() {
    let parent = Timestamp::new(1_700_000_000, 123_456_789).unwrap();
    let fetched = Timestamp::new(1_700_000_000, 123_456_000).unwrap();
    assert_eq!(
        key(&Value::Timestamp(parent)),
        key(&Value::Timestamp(fetched))
    );
    // Flooring, not truncation toward zero, before the epoch.
    let parent = Timestamp::new(-1, -500_000_001).unwrap();
    let fetched = Timestamp::new(-1, -500_001_000).unwrap();
    assert_eq!(
        key(&Value::Timestamp(parent)),
        key(&Value::Timestamp(fetched))
    );
    assert_ne!(
        key(&Value::Timestamp(fetched)),
        key(&Value::Timestamp(Timestamp::new(-1, -500_000_000).unwrap()))
    );
    let parent = Time::new(6, 30, 0, 123_456_789).unwrap();
    let fetched = Time::new(6, 30, 0, 123_456_000).unwrap();
    assert_eq!(key(&Value::Time(parent)), key(&Value::Time(fetched)));
}

#[test]
fn json_keys_canonicalize_deeply() {
    let int_form = Value::Json(serde_json::json!({"a": 1, "b": [2, {"c": 3}]}));
    let float_form = Value::Json(serde_json::json!({"b": [2.0, {"c": 3.0}], "a": 1.0}));
    assert_eq!(key(&int_form), key(&float_form));
    assert_ne!(
        key(&int_form),
        key(&Value::Json(
            serde_json::json!({"a": 1, "b": [2, {"c": 4}]})
        ))
    );
    // JSON null / string / bool stay distinct from numbers.
    assert_ne!(
        key(&Value::Json(serde_json::json!(null))),
        key(&Value::Json(serde_json::json!(0)))
    );
    assert_ne!(
        key(&Value::Json(serde_json::json!("1"))),
        key(&Value::Json(serde_json::json!(1)))
    );
    assert_ne!(
        key(&Value::Json(serde_json::json!(true))),
        key(&Value::Json(serde_json::json!(1)))
    );
    // Large u64 JSON numbers keep precision.
    let big = Value::Json(serde_json::json!(u64::MAX));
    let big_float = Value::Json(serde_json::json!(1.844_674_407_370_955_2e19));
    assert_ne!(key(&big), key(&big_float));
}

#[test]
fn array_keys_canonicalize_elementwise() {
    let nan_parent = Value::array(
        ArrayElementType::F64,
        vec![Value::F64(f64::NAN), Value::Null, Value::F64(-0.0)],
    )
    .unwrap();
    let nan_fetched = Value::array(
        ArrayElementType::F32,
        vec![Value::F32(f32::NAN), Value::Null, Value::F32(0.0)],
    )
    .unwrap();
    assert_eq!(key(&nan_parent), key(&nan_fetched));
    // Integer array against float array target context.
    let int_array = Value::array(
        ArrayElementType::I64,
        vec![Value::I64(9_007_199_254_740_993)],
    )
    .unwrap();
    let float_array = Value::array(
        ArrayElementType::F64,
        vec![Value::F64(9_007_199_254_740_992.0)],
    )
    .unwrap();
    let parent = ColumnType::Array(ArrayElementType::I64);
    let target = ColumnType::Array(ArrayElementType::F64);
    assert_eq!(
        key_for(&int_array, parent, target),
        key_for(&float_array, parent, target)
    );
    // Temporal array elements floor to microseconds.
    let parent = Value::array(
        ArrayElementType::Timestamp,
        vec![Value::Timestamp(
            Timestamp::new(1_700_000_000, 123_456_789).unwrap(),
        )],
    )
    .unwrap();
    let fetched = Value::array(
        ArrayElementType::Timestamp,
        vec![Value::Timestamp(
            Timestamp::new(1_700_000_000, 123_456_000).unwrap(),
        )],
    )
    .unwrap();
    assert_eq!(key(&parent), key(&fetched));
    // JSONB array elements canonicalize numerically.
    let parent = Value::array(
        ArrayElementType::Json,
        vec![Value::Json(serde_json::json!({"a": 1}))],
    )
    .unwrap();
    let fetched = Value::array(
        ArrayElementType::Json,
        vec![Value::Json(serde_json::json!({"a": 1.0}))],
    )
    .unwrap();
    assert_eq!(key(&parent), key(&fetched));
}

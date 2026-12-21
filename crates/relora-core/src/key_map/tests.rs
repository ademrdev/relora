//! Canonical-key unit tests.

use super::*;
use jiff::Timestamp;
use jiff::civil::Time;

fn key(value: &Value) -> CanonicalKey {
    CanonicalKey::new(
        Dialect::Postgres,
        value,
        ColumnType::Unknown,
        ColumnType::Unknown,
    )
}

fn key_for(value: &Value, parent: ColumnType, target: ColumnType) -> CanonicalKey {
    CanonicalKey::new(Dialect::Postgres, value, parent, target)
}

fn sqlite_key(value: &Value, parent: ColumnType, target: ColumnType) -> CanonicalKey {
    CanonicalKey::new(Dialect::Sqlite, value, parent, target)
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

/// M2 regression: SQLite canonicalization follows SQLite
/// comparison, not Postgres': no microsecond flooring, bool is
/// integer 0/1, int/real compare exactly, cross-storage text
/// spellings group with typed keys, JSON is exact text.
#[test]
fn sqlite_keys_follow_sqlite_comparison() {
    use ColumnType as Ty;
    // Nanosecond-distinct timestamps/times stay distinct.
    let a: Timestamp = "2026-12-21T01:02:03.000000001Z".parse().unwrap();
    let b: Timestamp = "2026-12-21T01:02:03.000000002Z".parse().unwrap();
    assert_ne!(
        sqlite_key(&Value::Timestamp(a), Ty::Timestamp, Ty::Timestamp),
        sqlite_key(&Value::Timestamp(b), Ty::Timestamp, Ty::Timestamp)
    );
    // ...while Postgres floors both to the same microsecond.
    assert_eq!(
        key_for(&Value::Timestamp(a), Ty::Timestamp, Ty::Timestamp),
        key_for(&Value::Timestamp(b), Ty::Timestamp, Ty::Timestamp)
    );
    let t1: Time = "01:02:03.000000001".parse().unwrap();
    let t2: Time = "01:02:03.000000002".parse().unwrap();
    assert_ne!(
        sqlite_key(&Value::Time(t1), Ty::Time, Ty::Time),
        sqlite_key(&Value::Time(t2), Ty::Time, Ty::Time)
    );
    // Bool matches integer 0/1 both directions.
    assert_eq!(
        sqlite_key(&Value::Bool(true), Ty::Bool, Ty::I64),
        sqlite_key(&Value::I64(1), Ty::Bool, Ty::I64)
    );
    assert_eq!(
        sqlite_key(&Value::I64(0), Ty::I64, Ty::Bool),
        sqlite_key(&Value::Bool(false), Ty::I64, Ty::Bool)
    );
    assert_ne!(
        key_for(&Value::Bool(true), Ty::Bool, Ty::I64),
        key_for(&Value::I64(1), Ty::Bool, Ty::I64)
    );
    // Exact int/real: 2^53+1 does not group with 2^53.0.
    assert_ne!(
        sqlite_key(&Value::I64(9_007_199_254_740_993), Ty::I64, Ty::F64),
        sqlite_key(&Value::F64(9_007_199_254_740_992.0), Ty::I64, Ty::F64)
    );
    // UUID text spellings (upper-case, braced) match the UUID.
    let uuid = Uuid::from_u128(0x550e_8400_e29b_41d4_a716_4466_5544_0000);
    for spelling in [
        uuid.to_string().to_uppercase(),
        format!("{{{uuid}}}"),
        uuid.simple().to_string(),
    ] {
        assert_eq!(
            sqlite_key(&Value::Text(spelling), Ty::Text, Ty::Uuid),
            sqlite_key(&Value::Uuid(uuid), Ty::Text, Ty::Uuid)
        );
    }
    // Text number against numeric column; plain text pair
    // stays exact text.
    assert_eq!(
        sqlite_key(&Value::Text("001".to_owned()), Ty::Text, Ty::I64),
        sqlite_key(&Value::I64(1), Ty::Text, Ty::I64)
    );
    assert_ne!(
        sqlite_key(&Value::Text("001".to_owned()), Ty::Text, Ty::Text),
        sqlite_key(&Value::Text("1".to_owned()), Ty::Text, Ty::Text)
    );
    // Timestamp/date/time text spellings match typed keys.
    assert_eq!(
        sqlite_key(
            &Value::Text("2026-12-21T01:02:03.000000001Z".to_owned()),
            Ty::Text,
            Ty::Timestamp
        ),
        sqlite_key(&Value::Timestamp(a), Ty::Text, Ty::Timestamp)
    );
    // JSON: exact serialization, 1 != 1.0, key order matters
    // only as serialized (serde_json object order is sorted
    // without preserve_order, so both spellings of the same
    // parsed value serialize identically).
    let one = Value::Json(serde_json::json!({"a": 1}));
    let one_float = Value::Json(serde_json::json!({"a": 1.0}));
    assert_ne!(
        sqlite_key(&one, Ty::Json, Ty::Json),
        sqlite_key(&one_float, Ty::Json, Ty::Json)
    );
    assert_eq!(
        key_for(&one, Ty::Json, Ty::Json),
        key_for(&one_float, Ty::Json, Ty::Json)
    );
    assert_eq!(
        sqlite_key(&one, Ty::Json, Ty::Text),
        sqlite_key(&Value::Text("{\"a\":1}".to_owned()), Ty::Json, Ty::Text)
    );
}

#[test]
fn same_type_scalar_fast_path_matches_general_path() {
    // The fast path must produce exactly the key the general
    // path produces, so a same-type parent still groups with
    // a fetched row whose value shape drifted (schema drift,
    // cross-width columns) and vice versa, on both dialects.
    let uuid = Uuid::from_u128(7);
    let date = Date::new(2026, 12, 21).unwrap();
    for (value, ty) in [
        (Value::I16(-3), ColumnType::I16),
        (Value::I32(16_777_217), ColumnType::I32),
        (Value::I64(9_007_199_254_740_993), ColumnType::I64),
        (Value::F32(1.5), ColumnType::F32),
        (Value::F64(-0.0), ColumnType::F64),
        (Value::F64(f64::NAN), ColumnType::F64),
        (Value::Uuid(uuid), ColumnType::Uuid),
        (Value::Date(date), ColumnType::Date),
    ] {
        assert_eq!(
            key_for(&value, ty, ty),
            key_for(&value, ColumnType::Unknown, ColumnType::Unknown),
            "{value:?}"
        );
        assert_eq!(
            sqlite_key(&value, ty, ty),
            sqlite_key(&value, ColumnType::Unknown, ColumnType::Unknown),
            "sqlite {value:?}"
        );
    }
    // Shape drift against a same-type pair still takes the
    // general path and groups numerically.
    assert_eq!(
        key_for(&Value::I64(5), ColumnType::I64, ColumnType::I64),
        key_for(&Value::I32(5), ColumnType::I64, ColumnType::I64)
    );
    assert_eq!(
        key_for(&Value::F64(5.0), ColumnType::F64, ColumnType::F64),
        key_for(&Value::I64(5), ColumnType::F64, ColumnType::F64)
    );
    // Distinct same-type values stay distinct (including the
    // i64 beyond f64 precision, which an exact integer pair
    // must not round).
    assert_ne!(
        key_for(
            &Value::I64(9_007_199_254_740_993),
            ColumnType::I64,
            ColumnType::I64
        ),
        key_for(
            &Value::I64(9_007_199_254_740_992),
            ColumnType::I64,
            ColumnType::I64
        )
    );
}

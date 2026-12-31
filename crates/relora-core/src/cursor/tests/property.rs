//! Property-based tests for cursors (spec 0001 PR 7).
//!
//! Invariants, stated precisely:
//!
//! - Encode/decode is the identity on key values (and encode is
//!   canonical: re-encoding decoded values reproduces the cursor).
//! - The encoded string itself has **no** ordering semantics — it
//!   is base64url JSON. Ordering lives in the keyset predicate
//!   [`cursor_condition`] builds, so that is what the ordering
//!   property checks: a candidate row satisfies the predicate
//!   exactly when it sorts strictly after the cursor row in the
//!   mixed-direction lexicographic order.
//! - Malformed or tampered input never panics: decode either
//!   rejects it with [`Error::InvalidQuery`] or returns key values
//!   that themselves re-encode and decode unchanged (a tampered
//!   cursor that still parses is a different valid cursor, never
//!   a half-valid one).

use jiff::Timestamp;
use jiff::civil::{Date, Time};
use proptest::prelude::*;
use uuid::Uuid;

use super::{MAX_CURSOR_BYTES, cursor_condition, decode_cursor, encode_cursor};
use crate::condition::{Condition, Direction, Op, Order};
use crate::error::Error;
use crate::meta::{ColumnFlags, ColumnMeta, ColumnType, TableMeta};
use crate::value::{ArrayElementType, Value};

const COLUMNS: &[ColumnMeta] = &[
    ColumnMeta::with_type("age", "age", ColumnFlags::NONE, ColumnType::I32),
    ColumnMeta::with_type("email", "email", ColumnFlags::NONE, ColumnType::Text),
    ColumnMeta::with_type("id", "id", ColumnFlags::NONE, ColumnType::I64),
];
const TABLE: TableMeta = TableMeta {
    name: "users",
    columns: COLUMNS,
};
const ANY_COLUMNS: &[ColumnMeta] = &[ColumnMeta::new("id", "id")];
const ANY_TABLE: TableMeta = TableMeta {
    name: "things",
    columns: ANY_COLUMNS,
};

fn direction() -> impl Strategy<Value = Direction> {
    prop_oneof![Just(Direction::Asc), Just(Direction::Desc)]
}

fn bounded_text(max_chars: usize) -> impl Strategy<Value = String> {
    proptest::collection::vec(any::<char>(), 0..=max_chars)
        .prop_map(|chars| chars.into_iter().collect())
}

fn timestamp() -> impl Strategy<Value = Timestamp> {
    // Years 0000..=9999 at nanosecond precision, pre-epoch
    // included; built from total nanoseconds so the sign of the
    // sub-second part can never disagree with the second part.
    (-62_167_219_200_i64..=253_402_300_799, 0_u32..1_000_000_000).prop_map(|(secs, nanos)| {
        Timestamp::from_nanosecond(i128::from(secs) * 1_000_000_000 + i128::from(nanos)).unwrap()
    })
}

fn date() -> impl Strategy<Value = Date> {
    // Day capped at 28 so every generated date exists; leap-day
    // and month-end boundaries are covered by example tests.
    (-9999_i16..=9999, 1_i8..=12, 1_i8..=28)
        .prop_map(|(year, month, day)| Date::new(year, month, day).unwrap())
}

fn time() -> impl Strategy<Value = Time> {
    (0_i8..24, 0_i8..60, 0_i8..60, 0_i32..1_000_000_000)
        .prop_map(|(h, m, s, ns)| Time::new(h, m, s, ns).unwrap())
}

fn json_value() -> impl Strategy<Value = serde_json::Value> {
    // No float leaves: `json!(f64::NAN)` silently becomes null,
    // which is a serde_json construction quirk, not a cursor
    // property. Integer/bool/null/string/array/object shapes
    // cover the tagged-JSON path.
    let leaf = prop_oneof![
        Just(serde_json::Value::Null),
        any::<bool>().prop_map(serde_json::Value::Bool),
        any::<i64>().prop_map(serde_json::Value::from),
        bounded_text(12).prop_map(serde_json::Value::String),
    ];
    leaf.prop_recursive(3, 16, 4, |inner| {
        prop_oneof![
            proptest::collection::vec(inner.clone(), 0..4).prop_map(serde_json::Value::Array),
            proptest::collection::vec((bounded_text(8), inner), 0..3)
                .prop_map(|pairs| { serde_json::Value::Object(pairs.into_iter().collect()) }),
        ]
    })
}

fn array_value() -> impl Strategy<Value = Value> {
    fn build(element: ArrayElementType, items: Vec<Value>) -> Value {
        Value::array(element, items).unwrap()
    }
    prop_oneof![
        proptest::collection::vec(proptest::option::of(any::<i64>()), 0..6).prop_map(|items| {
            build(
                ArrayElementType::I64,
                items
                    .into_iter()
                    .map(|item| item.map_or(Value::Null, Value::I64))
                    .collect(),
            )
        }),
        proptest::collection::vec(proptest::option::of(bounded_text(8)), 0..6).prop_map(|items| {
            build(
                ArrayElementType::Text,
                items
                    .into_iter()
                    .map(|item| item.map_or(Value::Null, Value::Text))
                    .collect(),
            )
        }),
        proptest::collection::vec(proptest::option::of(any::<bool>()), 0..6).prop_map(|items| {
            build(
                ArrayElementType::Bool,
                items
                    .into_iter()
                    .map(|item| item.map_or(Value::Null, Value::Bool))
                    .collect(),
            )
        }),
        proptest::collection::vec(proptest::option::of(any::<u128>()), 0..6).prop_map(|items| {
            build(
                ArrayElementType::Uuid,
                items
                    .into_iter()
                    .map(|item| item.map_or(Value::Null, |bits| Value::Uuid(Uuid::from_u128(bits))))
                    .collect(),
            )
        }),
    ]
}

/// Any value a cursor key may hold: every scalar shape plus
/// homogeneous arrays. Floats are finite only — non-finite keys
/// are an encode error by design (they cannot be ordered), and
/// NULL is excluded as a top-level key (it still appears as an
/// array element via [`array_value`]).
fn cursor_key_value() -> impl Strategy<Value = Value> {
    prop_oneof![
        any::<bool>().prop_map(Value::Bool),
        any::<i16>().prop_map(Value::I16),
        any::<i32>().prop_map(Value::I32),
        any::<i64>().prop_map(Value::I64),
        proptest::num::f32::ANY
            .prop_filter("finite", |v| v.is_finite())
            .prop_map(Value::F32),
        proptest::num::f64::ANY
            .prop_filter("finite", |v| v.is_finite())
            .prop_map(Value::F64),
        bounded_text(24).prop_map(Value::Text),
        proptest::collection::vec(any::<u8>(), 0..32).prop_map(Value::Bytes),
        any::<u128>().prop_map(|bits| Value::Uuid(Uuid::from_u128(bits))),
        timestamp().prop_map(Value::Timestamp),
        date().prop_map(Value::Date),
        time().prop_map(Value::Time),
        json_value().prop_map(Value::Json),
        array_value(),
    ]
}

fn typed_order(directions: [Direction; 3]) -> Vec<Order> {
    vec![
        Order {
            column: "age",
            direction: directions[0],
        },
        Order {
            column: "email",
            direction: directions[1],
        },
        Order {
            column: "id",
            direction: directions[2],
        },
    ]
}

/// The soundness invariant for untrusted cursor input: decode
/// never panics, an error is always `InvalidQuery`, and a
/// successful decode yields values that re-encode to a cursor
/// decoding to the same values.
fn assert_decode_is_sound(cursor: &str, table: &TableMeta, order: &[Order]) {
    match decode_cursor(cursor, table, order) {
        Ok(values) => {
            assert_eq!(values.len(), order.len());
            let re_encoded = encode_cursor(table, order, &values).unwrap();
            assert_eq!(decode_cursor(&re_encoded, table, order).unwrap(), values);
        }
        Err(error) => {
            assert!(matches!(error, Error::InvalidQuery { .. }), "{error:?}");
        }
    }
}

fn evaluate(condition: &Condition, row: &[(&str, i64)]) -> bool {
    match condition {
        Condition::Comparison { column, op, value } => {
            let candidate = row
                .iter()
                .find(|(name, _)| name == column)
                .map(|(_, v)| *v)
                .unwrap();
            let Value::I64(cursor_value) = value else {
                panic!("ordering property only builds i64 comparisons");
            };
            match op {
                Op::Eq => candidate == *cursor_value,
                Op::Gt => candidate > *cursor_value,
                Op::Lt => candidate < *cursor_value,
                _ => panic!("cursor predicate only uses Eq/Gt/Lt"),
            }
        }
        Condition::And(left, right) => evaluate(left, row) && evaluate(right, row),
        Condition::Or(left, right) => evaluate(left, row) || evaluate(right, row),
        _ => panic!("cursor predicate only builds comparisons under And/Or"),
    }
}

proptest! {
    // 128 cases per property: each case is pure CPU over small
    // inputs, so the whole file runs in well under a second
    // while still exploring far more shapes than example tests.
    #![proptest_config(ProptestConfig::with_cases(128))]

    #[test]
    fn prop_cursor_round_trip_typed_ordering_keys(
        age in any::<i32>(),
        email in bounded_text(32),
        id in any::<i64>(),
        directions in [direction(), direction(), direction()],
    ) {
        let order = typed_order(directions);
        let values = vec![Value::I32(age), Value::Text(email), Value::I64(id)];
        let cursor = encode_cursor(&TABLE, &order, &values).unwrap();
        prop_assert!(cursor.len() <= MAX_CURSOR_BYTES);
        let decoded = decode_cursor(&cursor, &TABLE, &order).unwrap();
        prop_assert_eq!(&decoded, &values);
        // Canonical: re-encoding the decoded keys reproduces the
        // exact cursor string.
        prop_assert_eq!(encode_cursor(&TABLE, &order, &decoded).unwrap(), cursor);
    }

    #[test]
    fn prop_cursor_round_trip_any_single_key_value(
        value in cursor_key_value(),
        direction in direction(),
    ) {
        let order = vec![Order { column: "id", direction }];
        let cursor = encode_cursor(&ANY_TABLE, &order, std::slice::from_ref(&value)).unwrap();
        prop_assert!(cursor.len() <= MAX_CURSOR_BYTES);
        prop_assert_eq!(
            decode_cursor(&cursor, &ANY_TABLE, &order).unwrap(),
            vec![value]
        );
    }

    #[test]
    fn prop_cursor_condition_matches_strictly_after_ordering(
        // Small range so equal leading keys (the tie-break path)
        // occur constantly, not by luck.
        cursor_a in -3_i64..=3,
        cursor_b in -3_i64..=3,
        candidate_a in -3_i64..=3,
        candidate_b in -3_i64..=3,
        directions in [direction(), direction()],
    ) {
        let order = vec![
            Order { column: "a", direction: directions[0] },
            Order { column: "b", direction: directions[1] },
        ];
        let condition = cursor_condition(
            &order,
            &[Value::I64(cursor_a), Value::I64(cursor_b)],
        );
        let actual = evaluate(&condition, &[("a", candidate_a), ("b", candidate_b)]);
        // Independent definition: lexicographic, per-direction,
        // strictly after; the cursor row itself is not after.
        let mut expected = false;
        for (direction, candidate, cursor) in [
            (directions[0], candidate_a, cursor_a),
            (directions[1], candidate_b, cursor_b),
        ] {
            if candidate != cursor {
                expected = match direction {
                    Direction::Asc => candidate > cursor,
                    Direction::Desc => candidate < cursor,
                };
                break;
            }
        }
        prop_assert_eq!(actual, expected);
    }

    #[test]
    fn prop_malformed_or_tampered_cursor_never_panics(
        candidate in prop_oneof![
            // Arbitrary text.
            bounded_text(200),
            // A valid cursor with one tamper applied.
            (any::<i32>(), bounded_text(16), any::<i64>(), 0_usize..5, any::<usize>())
                .prop_map(|(age, email, id, tamper, at)| {
                    let order = typed_order([Direction::Asc; 3]);
                    let values = vec![Value::I32(age), Value::Text(email), Value::I64(id)];
                    let mut cursor = encode_cursor(&TABLE, &order, &values).unwrap();
                    match tamper {
                        0 => { cursor.truncate(cursor.len().saturating_sub(1)); }
                        1 => {
                            let index = at % cursor.len();
                            let replacement = if cursor.as_bytes()[index] == b'A' { "B" } else { "A" };
                            cursor.replace_range(index..=index, replacement);
                        }
                        2 => cursor.insert(at % (cursor.len() + 1), 'A'),
                        3 => cursor.push('A'),
                        _ => {
                            let index = at % cursor.len();
                            cursor.replace_range(index..=index, "=");
                        }
                    }
                    cursor
                }),
        ],
    ) {
        let order = typed_order([Direction::Asc; 3]);
        assert_decode_is_sound(&candidate, &TABLE, &order);
    }

    #[test]
    fn prop_oversized_cursor_always_rejected(
        extra in 1_usize..=2048,
        fill in proptest::sample::select(vec!['A', 'a', '0', '-', '_']),
    ) {
        let cursor: String = std::iter::repeat_n(fill, MAX_CURSOR_BYTES + extra).collect();
        let order = typed_order([Direction::Asc; 3]);
        let error = decode_cursor(&cursor, &TABLE, &order).unwrap_err();
        prop_assert!(matches!(error, Error::InvalidQuery { .. }), "{error:?}");
    }
}

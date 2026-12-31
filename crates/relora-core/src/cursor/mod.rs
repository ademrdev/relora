//! Keyset-pagination cursors.
//!
//! A cursor encodes the table name, the ordering columns (with
//! directions), and the last returned row's values for them, as
//! versioned JSON wrapped in base64url. It is value-based: rows
//! inserted or deleted before the cursor position do not shift
//! later pages, unlike offsets.
//!
//! # Cursors are not secret
//!
//! The encoding is **unsigned and unencrypted**: anyone holding a
//! cursor can base64-decode it and read the ordering values, and
//! can forge cursors pointing at arbitrary positions. Treat
//! cursors as untrusted input — decoding validates structure,
//! version, table, ordering match, and value types against the
//! model metadata, and every value is still bound as a parameter,
//! so a forged cursor can only page within rows the query already
//! exposes. Ordering by a sensitive column is rejected (the
//! cursor would disclose its values); never treat a cursor as
//! an authorization token. Error messages never echo cursor
//! contents.
//! Cursors are capped at 4 KiB; ordering values too large to fit
//! are an error rather than an unbounded token.

mod base64url;
mod payload;
mod scanner;
mod tagged;

pub(crate) use payload::{cursor_condition, decode_cursor, encode_cursor};

#[cfg(test)]
use base64url::{base64url_decode, base64url_encode};
#[cfg(test)]
use jiff::Timestamp;
#[cfg(test)]
use jiff::civil::{Date, Time};
#[cfg(test)]
use tagged::untag_value;
#[cfg(test)]
use uuid::Uuid;

#[cfg(test)]
use crate::condition::{Direction, Order};
use crate::error::Error;
#[cfg(test)]
use crate::meta::TableMeta;
#[cfg(test)]
use crate::value::{ArrayElementType, Value};

/// Cursor format version.
const CURSOR_VERSION: u64 = 2;

/// Maximum encoded cursor length in bytes. Checked before any
/// decoding work so oversized input is rejected fast.
pub(crate) const MAX_CURSOR_BYTES: usize = 4096;

/// Maximum JSON nesting depth inside a cursor payload. The raw
/// scanner enforces this before `serde_json` parsing or untagging
/// recurse, so forged cursors cannot overflow the stack.
const MAX_CURSOR_DEPTH: usize = 32;

/// Generic cursor error; contents are never echoed.
fn invalid_cursor() -> Error {
    Error::invalid_query("invalid pagination cursor")
}

#[cfg(test)]
#[path = "tests/property.rs"]
mod property_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::{ColumnFlags, ColumnMeta, ColumnType};

    const COLUMNS: &[ColumnMeta] = &[
        ColumnMeta::with_type("age", "age", ColumnFlags::NONE, ColumnType::I32),
        ColumnMeta::with_type("email", "email", ColumnFlags::NONE, ColumnType::Text),
        ColumnMeta::with_type("id", "id", ColumnFlags::NONE, ColumnType::I64),
        ColumnMeta::with_type("score", "score", ColumnFlags::NONE, ColumnType::F64),
    ];
    const TABLE: TableMeta = TableMeta {
        name: "users",
        columns: COLUMNS,
    };
    const OTHER_TABLE: TableMeta = TableMeta {
        name: "admins",
        columns: COLUMNS,
    };
    const ANY_COLUMNS: &[ColumnMeta] = &[ColumnMeta::new("id", "id")];
    const ANY_TABLE: TableMeta = TableMeta {
        name: "things",
        columns: ANY_COLUMNS,
    };

    fn order() -> Vec<Order> {
        vec![
            Order {
                column: "age",
                direction: Direction::Desc,
            },
            Order {
                column: "email",
                direction: Direction::Asc,
            },
            Order {
                column: "id",
                direction: Direction::Asc,
            },
        ]
    }

    #[test]
    fn cursor_round_trip_all_types() {
        let values = vec![
            Value::I32(36),
            Value::Text("ada@example.com".to_owned()),
            Value::I64(7),
        ];
        let cursor = encode_cursor(&TABLE, &order(), &values).unwrap();
        // Not secret: base64url is an encoding, not encryption.
        // The plaintext is recoverable by anyone holding the cursor.
        let decoded = String::from_utf8(base64url_decode(&cursor).unwrap()).unwrap();
        assert!(decoded.contains("ada@example.com"), "{decoded}");
        assert_eq!(decode_cursor(&cursor, &TABLE, &order()).unwrap(), values);

        // Unknown-typed column accepts every value shape.
        let single = vec![Order {
            column: "id",
            direction: Direction::Asc,
        }];
        for value in [
            Value::Bool(true),
            Value::I16(-3),
            Value::F32(1.5),
            Value::F64(-2.25),
            Value::Bytes(vec![0, 159, 255]),
            Value::Uuid(Uuid::from_u128(9)),
            Value::Timestamp(Timestamp::new(1_700_000_000, 123).unwrap()),
            Value::Date(Date::new(2026, 12, 21).unwrap()),
            Value::Time(Time::new(6, 30, 0, 5).unwrap()),
            Value::Json(serde_json::json!({"k": [1, "x"]})),
            Value::array(ArrayElementType::Text, vec![Value::Text("a".to_owned())]).unwrap(),
        ] {
            let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&value)).unwrap();
            assert_eq!(
                decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
                vec![value],
                "round trip failed"
            );
        }
    }

    #[test]
    fn cursor_temporal_text_forms() {
        // Offsets normalize to the instant they denote, and the
        // pre-jiff offset form (`+00:00`) still decodes.
        let utc = untag_value(
            &serde_json::json!(["timestamp", "2026-12-21T03:00:00.123456789+00:00"]),
            0,
        )
        .unwrap();
        let jakarta = untag_value(
            &serde_json::json!(["timestamp", "2026-12-21T10:00:00.123456789+07:00"]),
            0,
        )
        .unwrap();
        assert_eq!(utc, jakarta);
        assert_eq!(
            utc,
            Value::Timestamp("2026-12-21T03:00:00.123456789Z".parse().unwrap())
        );
        // A naive civil datetime is not an instant: rejected.
        assert!(untag_value(&serde_json::json!(["timestamp", "2026-12-21T03:00:00"]), 0).is_err());
        assert!(untag_value(&serde_json::json!(["timestamp", "infinity"]), 0).is_err());
        // Date/time text forms, including invalid calendar dates.
        assert_eq!(
            untag_value(&serde_json::json!(["date", "2024-02-29"]), 0).unwrap(),
            Value::Date(Date::new(2024, 2, 29).unwrap())
        );
        assert!(untag_value(&serde_json::json!(["date", "2023-02-29"]), 0).is_err());
        assert_eq!(
            untag_value(&serde_json::json!(["time", "23:59:59.999999999"]), 0).unwrap(),
            Value::Time(Time::new(23, 59, 59, 999_999_999).unwrap())
        );
        assert!(untag_value(&serde_json::json!(["time", "24:00:00"]), 0).is_err());
    }

    #[test]
    fn cursor_rejects_garbage_wrong_table_ordering_and_types() {
        for bad in ["", "!!!", "a", "eyJ2IjoyfQ"] {
            assert!(decode_cursor(bad, &TABLE, &order()).is_err(), "{bad:?}");
        }
        let values = vec![Value::I32(1), Value::Text("x".to_owned()), Value::I64(2)];
        let cursor = encode_cursor(&TABLE, &order(), &values).unwrap();
        // Bound to its table.
        assert!(decode_cursor(&cursor, &OTHER_TABLE, &order()).is_err());
        // Bound to its ordering.
        let mut other = order();
        other[0].direction = Direction::Asc;
        assert!(decode_cursor(&cursor, &TABLE, &other).is_err());
        // Wrong-typed keys (forged or mismatched) are InvalidQuery.
        let wrong = vec![
            Value::Text("36".to_owned()),
            Value::Text("x".to_owned()),
            Value::I64(2),
        ];
        assert!(encode_cursor(&TABLE, &order(), &wrong).is_err());
        // Forge one by hand: correct table/order, text where the
        // age column is i32.
        let forged_payload = serde_json::json!({
            "v": CURSOR_VERSION,
            "t": "users",
            "o": [["age", "desc"], ["email", "asc"], ["id", "asc"]],
            "k": [["text", "36"], ["text", "x"], ["i64", 2]],
        });
        let forged = base64url_encode(forged_payload.to_string().as_bytes());
        let err = decode_cursor(&forged, &TABLE, &order()).unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
        // NULL and non-finite keys cannot be encoded.
        assert!(encode_cursor(&TABLE, &order(), &[Value::Null, Value::Null, Value::Null]).is_err());
        let single = vec![Order {
            column: "score",
            direction: Direction::Asc,
        }];
        assert!(encode_cursor(&TABLE, &single, &[Value::F64(f64::NAN)]).is_err());
    }

    #[test]
    fn cursor_rejects_duplicate_extra_and_misshapen_keys() {
        let forge = |payload: &str| base64url_encode(payload.as_bytes());
        let valid = r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#;
        assert!(decode_cursor(&forge(valid), &TABLE, &order()).is_ok());
        for bad in [
            // Duplicate key (serde_json would keep the last).
            r#"{"v":2,"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Duplicate smuggled via unicode escape.
            r#"{"v":2,"\u0076":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Extra key.
            r#"{"v":2,"t":"users","x":1,"o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Missing key.
            r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]]}"#,
            // Ordering entry with an extra element.
            r#"{"v":2,"t":"users","o":[["age","desc","x"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}"#,
            // Tagged key with an extra element.
            r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1,9],["text","x"],["i64",2]]}"#,
            // Trailing garbage after the object.
            r#"{"v":2,"t":"users","o":[["age","desc"],["email","asc"],["id","asc"]],"k":[["i32",1],["text","x"],["i64",2]]}x"#,
        ] {
            assert!(
                decode_cursor(&forge(bad), &TABLE, &order()).is_err(),
                "must reject: {bad}"
            );
        }
    }

    #[test]
    fn cursor_rejects_sensitive_ordering_columns() {
        const SENSITIVE_COLUMNS: &[ColumnMeta] = &[
            ColumnMeta::with_type("secret", "secret", ColumnFlags::SENSITIVE, ColumnType::Text),
            ColumnMeta::with_type("id", "id", ColumnFlags::NONE, ColumnType::I64),
        ];
        const SENSITIVE_TABLE: TableMeta = TableMeta {
            name: "vault",
            columns: SENSITIVE_COLUMNS,
        };
        let order = vec![Order {
            column: "secret",
            direction: Direction::Asc,
        }];
        // Neither encode nor decode lets a sensitive value into
        // a cursor.
        assert!(
            encode_cursor(
                &SENSITIVE_TABLE,
                &order,
                &[Value::Text("hunter2".to_owned())]
            )
            .is_err()
        );
        let forged = base64url_encode(
            serde_json::json!({
                "v": CURSOR_VERSION,
                "t": "vault",
                "o": [["secret", "asc"]],
                "k": [["text", "hunter2"]],
            })
            .to_string()
            .as_bytes(),
        );
        assert!(decode_cursor(&forged, &SENSITIVE_TABLE, &order).is_err());
    }

    #[test]
    fn cursor_length_cap() {
        // Oversized input is rejected before decoding.
        let huge = "A".repeat(MAX_CURSOR_BYTES + 1);
        assert!(decode_cursor(&huge, &TABLE, &order()).is_err());
        // Ordering values too large to fit are an encode error.
        let values = vec![Value::I32(1), Value::Text("x".repeat(8192)), Value::I64(2)];
        assert!(encode_cursor(&TABLE, &order(), &values).is_err());
    }

    #[test]
    fn expanded_predicate_mixed_directions() {
        let values = vec![
            Value::I32(36),
            Value::Text("ada@example.com".to_owned()),
            Value::I64(7),
        ];
        let condition = cursor_condition(&order(), &values);
        let mut params = Vec::new();
        let mut sql = String::new();
        condition.write_sql(&mut sql, &mut params).unwrap();
        assert_eq!(
            sql,
            "((\"age\" < $1 OR (\"age\" = $2 AND \"email\" > $3)) OR \
             (\"age\" = $4 AND (\"email\" = $5 AND \"id\" > $6)))"
        );
        assert_eq!(params.len(), 6);
    }

    #[test]
    fn cursor_array_null_elements_round_trip() {
        let single = vec![Order {
            column: "id",
            direction: Direction::Asc,
        }];
        // NULL elements inside an array ordering value round-trip
        // via the null tag.
        let value = Value::array(
            ArrayElementType::Text,
            vec![Value::Text("a".to_owned()), Value::Null, Value::Null],
        )
        .unwrap();
        let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&value)).unwrap();
        assert_eq!(
            decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
            vec![value]
        );
        // A forged top-level NULL key is still rejected, as is a
        // null tag with a non-null payload.
        for forged in [
            serde_json::json!({"v": 2, "t": "things", "o": [["id", "asc"]],
                               "k": [["null", null]]}),
            serde_json::json!({"v": 2, "t": "things", "o": [["id", "asc"]],
                               "k": [["array", "text", [["null", 1]]]]}),
        ] {
            let forged = base64url_encode(forged.to_string().as_bytes());
            let err = decode_cursor(&forged, &ANY_TABLE, &single).unwrap_err();
            assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
        }
    }

    #[test]
    fn cursor_deep_nesting_is_invalid_query_not_stack_overflow() {
        // ~1,400 nested arrays fit the 4 KiB cap after base64;
        // without a depth cap the scanner recursed per level and
        // overflowed small stacks. Run on a 128 KiB stack to prove
        // the cap, not the stack size, is what saves us.
        let depth = 1400;
        let payload = format!(
            "{{\"v\":2,\"t\":\"things\",\"o\":[[\"id\",\"asc\"]],\"k\":{}{}}}",
            "[".repeat(depth),
            "]".repeat(depth)
        );
        let cursor = base64url_encode(payload.as_bytes());
        assert!(cursor.len() <= MAX_CURSOR_BYTES, "{}", cursor.len());
        let handle = std::thread::Builder::new()
            .stack_size(128 * 1024)
            .spawn(move || {
                let single = vec![Order {
                    column: "id",
                    direction: Direction::Asc,
                }];
                decode_cursor(&cursor, &ANY_TABLE, &single)
            })
            .unwrap();
        let err = handle.join().unwrap().unwrap_err();
        assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");

        // Deeply nested JSON ordering values are refused at
        // encode time (so no undecodable cursor is issued);
        // moderately nested JSON still round-trips.
        let single = vec![Order {
            column: "id",
            direction: Direction::Asc,
        }];
        let mut deep = serde_json::json!(1);
        for _ in 0..(MAX_CURSOR_DEPTH + 8) {
            deep = serde_json::json!([deep]);
        }
        assert!(encode_cursor(&ANY_TABLE, &single, &[Value::Json(deep)]).is_err());
        // Boundary: JSON nested exactly to the encode limit
        // still round-trips through the scanner cap.
        let mut boundary = serde_json::json!(1);
        for _ in 0..(MAX_CURSOR_DEPTH - 2) {
            boundary = serde_json::json!([boundary]);
        }
        let boundary = Value::Json(boundary);
        let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&boundary)).unwrap();
        assert_eq!(
            decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
            vec![boundary]
        );
        let shallow = Value::Json(serde_json::json!({"a": [[[{"b": [1, null]}]]]}));
        let cursor = encode_cursor(&ANY_TABLE, &single, std::slice::from_ref(&shallow)).unwrap();
        assert_eq!(
            decode_cursor(&cursor, &ANY_TABLE, &single).unwrap(),
            vec![shallow]
        );
    }

    #[test]
    fn base64url_round_trip() {
        for bytes in [&b""[..], b"f", b"fo", b"foo", b"foob", b"fooba", b"foobar"] {
            let encoded = base64url_encode(bytes);
            assert_eq!(base64url_decode(&encoded).unwrap(), bytes);
        }
        assert_eq!(base64url_encode(b"foobar"), "Zm9vYmFy");
        assert!(base64url_decode("Zm9v YmFy").is_err());
        assert!(base64url_decode("Z").is_err());
        assert!(base64url_decode("Zm9v+YmFy").is_err());
    }
}

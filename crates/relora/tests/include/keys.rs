//! Key-normalization regressions (audit M2) against the stub:
//! key columns whose Rust types differ across a relation must
//! still group fetched rows back to parents the way Postgres
//! compared them in the `IN` list — int against float (both
//! ways, including beyond `f64` exact-integer range against a
//! float target), sub-microsecond `TIMESTAMPTZ`/`TIME` parent
//! keys, `JSONB` numeric equivalence, and NaN float-array
//! keys. A fetched row matching no parent is an error, never
//! silently dropped. Real Postgres behavior is in
//! `postgres_include_keys.rs`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::Model as DeriveModel;
use relora::core::Error;
use relora::jiff::Timestamp;
use relora::jiff::civil::Time;

use crate::support::Stub;

/// Integer-keyed parent, float foreign key on the target.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "children", target = FloatChild, foreign_key = "author_key"))]
pub struct IntParent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
}

/// Float foreign key referencing [`IntParent`].
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct FloatChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Float foreign key.
    pub author_key: Option<f64>,
}

/// Float-keyed parent (referenced column, not the PK).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "children", target = IntChild, foreign_key = "author_key", local_key = "key"))]
pub struct FloatParent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Referenced float key.
    pub key: f64,
}

/// Integer foreign key referencing [`FloatParent`].
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct IntChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Integer foreign key.
    pub author_key: i64,
}

/// `i32`-keyed parent, `f32` foreign key on the target.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "children", target = F32Child, foreign_key = "author_key"))]
pub struct I32Parent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i32,
}

/// `f32` foreign key referencing an integer parent.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct F32Child {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// `f32` foreign key.
    pub author_key: f32,
}

/// `f32`-keyed parent (referenced column, not the PK).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "children", target = IntChild, foreign_key = "author_key", local_key = "key"))]
pub struct F32Parent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Referenced `f32` key.
    pub key: f32,
}

/// Temporal-keyed parent: timestamp and time referenced
/// columns carrying sub-microsecond nanoseconds in memory.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "stamped", target = StampChild, foreign_key = "stamp", local_key = "stamp"))]
#[relora(has_many(name = "timed", target = TimeChild, foreign_key = "at", local_key = "at"))]
pub struct TemporalParent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Referenced timestamp key.
    pub stamp: Timestamp,
    /// Referenced time key.
    pub at: Time,
}

/// Timestamp foreign key (microsecond precision, as fetched).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct StampChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Timestamp foreign key.
    pub stamp: Timestamp,
}

/// Time foreign key (microsecond precision, as fetched).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct TimeChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Time foreign key.
    pub at: Time,
}

/// JSONB-keyed parent.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "children", target = JsonChild, foreign_key = "doc", local_key = "doc"))]
pub struct JsonParent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Referenced JSONB key.
    pub doc: serde_json::Value,
}

/// JSONB foreign key.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct JsonChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// JSONB foreign key.
    pub doc: serde_json::Value,
}

/// Float-array-keyed parent (NaN element).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(has_many(name = "children", target = ArrayChild, foreign_key = "keys", local_key = "keys"))]
pub struct ArrayParent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Referenced float-array key.
    pub keys: Vec<f64>,
}

/// Float-array foreign key.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
pub struct ArrayChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Float-array foreign key.
    pub keys: Vec<f64>,
}

#[tokio::test]
async fn int_parent_groups_float_children() {
    let stub = Stub::default();
    stub.queue(&[IntParent { id: 1 }, IntParent { id: 2 }]);
    stub.queue(&[
        FloatChild {
            id: 10,
            author_key: Some(1.0),
        },
        FloatChild {
            id: 11,
            author_key: Some(2.0),
        },
    ]);
    let parents = IntParent::query()
        .include(IntParent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(parents[0].children()[0].id, 10);
    assert_eq!(parents[1].children()[0].id, 11);
}

#[tokio::test]
async fn large_int_parent_groups_float_child_as_postgres_compared() {
    // Postgres converts the i64 parent key to f64 for
    // `float8 IN (...)`: 2^53+1 matches the fetched 2^53.0,
    // and grouping must agree instead of dropping the row.
    let stub = Stub::default();
    stub.queue(&[IntParent {
        id: 9_007_199_254_740_993,
    }]);
    stub.queue(&[FloatChild {
        id: 10,
        author_key: Some(9_007_199_254_740_992.0),
    }]);
    let parents = IntParent::query()
        .include(IntParent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(parents[0].children().len(), 1);
}

#[tokio::test]
async fn float_parent_groups_int_children() {
    let stub = Stub::default();
    stub.queue(&[FloatParent { id: 1, key: 1.0 }]);
    stub.queue(&[IntChild {
        id: 10,
        author_key: 1,
    }]);
    let parents = FloatParent::query()
        .include(FloatParent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(parents[0].children()[0].id, 10);
}

#[tokio::test]
async fn sub_microsecond_temporal_parent_keys_group() {
    // The parent row in memory carries nanoseconds; binding
    // floors to microseconds, and the fetched child key is at
    // microsecond precision. Grouping must floor too.
    let stamp_parent = Timestamp::new(1_700_000_000, 123_456_789).unwrap();
    let stamp_child = Timestamp::new(1_700_000_000, 123_456_000).unwrap();
    let time_parent = Time::new(6, 30, 0, 123_456_789).unwrap();
    let time_child = Time::new(6, 30, 0, 123_456_000).unwrap();
    let stub = Stub::default();
    stub.queue(&[TemporalParent {
        id: 1,
        stamp: stamp_parent,
        at: time_parent,
    }]);
    stub.queue(&[StampChild {
        id: 10,
        stamp: stamp_child,
    }]);
    stub.queue(&[TimeChild {
        id: 20,
        at: time_child,
    }]);
    let parents = TemporalParent::query()
        .include(TemporalParent::STAMPED)
        .include(TemporalParent::TIMED)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(parents[0].stamped()[0].id, 10);
    assert_eq!(parents[0].timed()[0].id, 20);

    // Lazy loading from a hand-held parent row groups the
    // same way.
    let stub = Stub::default();
    stub.queue(&[StampChild {
        id: 10,
        stamp: stamp_child,
    }]);
    let parent = TemporalParent {
        id: 1,
        stamp: stamp_parent,
        at: time_parent,
    };
    let stamped = parent.stamped(&stub).await.unwrap();
    assert_eq!(stamped.len(), 1);
}

#[tokio::test]
async fn jsonb_numeric_keys_group() {
    let stub = Stub::default();
    stub.queue(&[JsonParent {
        id: 1,
        doc: serde_json::json!({"a": 1, "b": [2, {"c": 3}]}),
    }]);
    stub.queue(&[JsonChild {
        id: 10,
        doc: serde_json::json!({"b": [2.0, {"c": 3.0}], "a": 1.0}),
    }]);
    let parents = JsonParent::query()
        .include(JsonParent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(parents[0].children()[0].id, 10);
}

#[tokio::test]
async fn nan_float_array_keys_group() {
    let stub = Stub::default();
    stub.queue(&[ArrayParent {
        id: 1,
        keys: vec![f64::NAN, -0.0],
    }]);
    stub.queue(&[ArrayChild {
        id: 10,
        keys: vec![f64::NAN, 0.0],
    }]);
    let parents = ArrayParent::query()
        .include(ArrayParent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(parents[0].children()[0].id, 10);
}

#[tokio::test]
async fn unmatched_fetched_row_is_error_not_dropped() {
    // A fetched child whose key matches no parent (outside
    // the IN list) errors instead of vanishing.
    let stub = Stub::default();
    stub.queue(&[IntParent { id: 1 }]);
    stub.queue(&[FloatChild {
        id: 10,
        author_key: Some(99.0),
    }]);
    let err = IntParent::query()
        .include(IntParent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert!(err.to_string().contains("matches no parent"), "{err}");

    // A fetched child with a null key likewise: IN never
    // matches NULL, so the row cannot belong to a parent.
    let stub = Stub::default();
    stub.queue(&[IntParent { id: 1 }]);
    stub.queue(&[FloatChild {
        id: 10,
        author_key: None,
    }]);
    let err = IntParent::query()
        .include(IntParent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert!(err.to_string().contains("matches no parent"), "{err}");
}

#[tokio::test]
async fn int_parents_against_float4_child_do_not_merge() {
    // Postgres compares int against float4 in float8, so
    // 16777217 does not match the f32 key 16777216: the two
    // parents stay distinct in either order, and only the
    // 16777216 parent groups the child. (Real Postgres
    // behavior is in `postgres_include_keys.rs`.)
    for parents in [
        [I32Parent { id: 16_777_216 }, I32Parent { id: 16_777_217 }],
        [I32Parent { id: 16_777_217 }, I32Parent { id: 16_777_216 }],
    ] {
        let stub = Stub::default();
        stub.queue(&parents);
        stub.queue(&[F32Child {
            id: 10,
            author_key: 16_777_216.0,
        }]);
        let loaded = I32Parent::query()
            .include(I32Parent::CHILDREN)
            .fetch_all(&stub)
            .await
            .unwrap();
        for parent in &loaded {
            if parent.model().id == 16_777_216 {
                assert_eq!(parent.children().len(), 1);
                assert_eq!(parent.children()[0].id, 10);
            } else {
                assert!(parent.children().is_empty());
            }
        }
    }
}

#[tokio::test]
async fn float4_parent_groups_int_child_as_postgres_compared() {
    // Reverse direction: Postgres compares f32 against i64
    // in float8, so the f32 key 2^53 matches the fetched i64
    // key 2^53+1 and grouping must agree.
    let stub = Stub::default();
    stub.queue(&[F32Parent {
        id: 1,
        key: 9_007_199_254_740_992.0,
    }]);
    stub.queue(&[IntChild {
        id: 10,
        author_key: 9_007_199_254_740_993,
    }]);
    let parents = F32Parent::query()
        .include(F32Parent::CHILDREN)
        .fetch_all(&stub)
        .await
        .unwrap();
    assert_eq!(parents[0].children()[0].id, 10);
}

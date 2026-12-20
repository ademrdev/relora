//! Relation key normalization against a real Postgres, gated
//! by `RELORA_TEST_DATABASE_URL` (no-op pass without it):
//! int↔float key columns (including beyond `f64`
//! exact-integer range), sub-microsecond temporal parent
//! keys, `JSONB` numeric equivalence, and NaN float-array
//! keys must group fetched rows back to parents exactly as
//! Postgres compared them in the `IN` list — never drop them.
//! Stub counterparts are in `include/keys.rs`.
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::core::AssertSqlSafe;
use relora::jiff::Timestamp;
use relora::jiff::civil::Time;
use relora::{Database, Model as DeriveModel};

/// Integer-keyed parent, float foreign key on the target.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_int_parents")]
#[relora(has_many(name = "children", target = FloatChild, foreign_key = "author_key"))]
pub struct IntParent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
}

/// Float foreign key referencing [`IntParent`].
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_float_children")]
pub struct FloatChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Float foreign key.
    pub author_key: f64,
}

/// Float-keyed parent (referenced column, not the PK).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_float_parents")]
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
#[relora(table = "relora_p3k_int_children")]
pub struct IntChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Integer foreign key.
    pub author_key: i64,
}

/// `i32`-keyed parent, `f32` foreign key on the target.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_i32_parents")]
#[relora(has_many(name = "children", target = F32Child, foreign_key = "author_key"))]
pub struct I32Parent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i32,
}

/// `i64`-keyed parent, `f32` foreign key on the target.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_i64_parents")]
#[relora(has_many(name = "children", target = F32Child, foreign_key = "author_key"))]
pub struct I64Parent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
}

/// `f32` foreign key referencing an integer parent.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_f32_children")]
pub struct F32Child {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// `f32` foreign key.
    pub author_key: f32,
}

/// `f32`-keyed parent (referenced column, not the PK).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_f32_parents")]
#[relora(has_many(name = "children", target = IntChild, foreign_key = "author_key", local_key = "key"))]
pub struct F32Parent {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Referenced `f32` key.
    pub key: f32,
}

/// Temporal-keyed parent.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_temporal_parents")]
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

/// Timestamp foreign key.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_stamp_children")]
pub struct StampChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Timestamp foreign key.
    pub stamp: Timestamp,
}

/// Time foreign key.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_time_children")]
pub struct TimeChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Time foreign key.
    pub at: Time,
}

/// JSONB-keyed parent.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_json_parents")]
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
#[relora(table = "relora_p3k_json_children")]
pub struct JsonChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// JSONB foreign key.
    pub doc: serde_json::Value,
}

/// Float-array-keyed parent (NaN element).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p3k_array_parents")]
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
#[relora(table = "relora_p3k_array_children")]
pub struct ArrayChild {
    /// Primary key.
    #[relora(primary_key)]
    pub id: i64,
    /// Float-array foreign key.
    pub keys: Vec<f64>,
}

const TABLES: &[&str] = &[
    "relora_p3k_f32_children",
    "relora_p3k_i32_parents",
    "relora_p3k_i64_parents",
    "relora_p3k_f32_parents",
    "relora_p3k_float_children",
    "relora_p3k_int_parents",
    "relora_p3k_int_children",
    "relora_p3k_float_parents",
    "relora_p3k_stamp_children",
    "relora_p3k_time_children",
    "relora_p3k_temporal_parents",
    "relora_p3k_json_children",
    "relora_p3k_json_parents",
    "relora_p3k_array_children",
    "relora_p3k_array_parents",
];

const SCHEMA: &[&str] = &[
    "CREATE TABLE relora_p3k_i32_parents (id INTEGER PRIMARY KEY)",
    "CREATE TABLE relora_p3k_i64_parents (id BIGINT PRIMARY KEY)",
    "CREATE TABLE relora_p3k_f32_children (id BIGINT PRIMARY KEY, author_key REAL NOT NULL)",
    "CREATE TABLE relora_p3k_f32_parents (id BIGINT PRIMARY KEY, key REAL NOT NULL)",
    "CREATE TABLE relora_p3k_int_parents (id BIGINT PRIMARY KEY)",
    "CREATE TABLE relora_p3k_float_children (id BIGINT PRIMARY KEY, author_key DOUBLE PRECISION NOT NULL)",
    "CREATE TABLE relora_p3k_float_parents (id BIGINT PRIMARY KEY, key DOUBLE PRECISION NOT NULL)",
    "CREATE TABLE relora_p3k_int_children (id BIGINT PRIMARY KEY, author_key BIGINT NOT NULL)",
    "CREATE TABLE relora_p3k_temporal_parents (id BIGINT PRIMARY KEY, stamp TIMESTAMPTZ NOT NULL, at TIME NOT NULL)",
    "CREATE TABLE relora_p3k_stamp_children (id BIGINT PRIMARY KEY, stamp TIMESTAMPTZ NOT NULL)",
    "CREATE TABLE relora_p3k_time_children (id BIGINT PRIMARY KEY, at TIME NOT NULL)",
    "CREATE TABLE relora_p3k_json_parents (id BIGINT PRIMARY KEY, doc JSONB NOT NULL)",
    "CREATE TABLE relora_p3k_json_children (id BIGINT PRIMARY KEY, doc JSONB NOT NULL)",
    "CREATE TABLE relora_p3k_array_parents (id BIGINT PRIMARY KEY, keys DOUBLE PRECISION[] NOT NULL)",
    "CREATE TABLE relora_p3k_array_children (id BIGINT PRIMARY KEY, keys DOUBLE PRECISION[] NOT NULL)",
];

#[tokio::test]
async fn cross_type_keys_group_against_postgres() {
    let Ok(url) = std::env::var("RELORA_TEST_DATABASE_URL") else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    for table in TABLES {
        db.raw_execute(
            AssertSqlSafe(&format!("DROP TABLE IF EXISTS {table}")),
            vec![],
        )
        .await
        .unwrap();
    }
    for statement in SCHEMA {
        db.raw_execute(AssertSqlSafe(statement), vec![])
            .await
            .unwrap();
    }
    let result = run(&db).await;
    for table in TABLES {
        db.raw_execute(
            AssertSqlSafe(&format!("DROP TABLE IF EXISTS {table}")),
            vec![],
        )
        .await
        .unwrap();
    }
    db.close().await;
    result.unwrap();
}

async fn run(db: &Database) -> relora::Result<()> {
    // Int parent -> float children, including a parent key
    // beyond f64 exact-integer range (Postgres converts it to
    // f64 for the IN comparison; grouping must agree).
    IntParent::insert(db, NewIntParent { id: 1 }).await?;
    IntParent::insert(
        db,
        NewIntParent {
            id: 9_007_199_254_740_993,
        },
    )
    .await?;
    FloatChild::insert(
        db,
        NewFloatChild {
            id: 10,
            author_key: 1.0,
        },
    )
    .await?;
    FloatChild::insert(
        db,
        NewFloatChild {
            id: 11,
            author_key: 9_007_199_254_740_992.0,
        },
    )
    .await?;
    let parents = IntParent::query()
        .include(IntParent::CHILDREN)
        .order_by(IntParent::ID.asc())
        .fetch_all(db)
        .await?;
    assert_eq!(parents[0].children()[0].id, 10);
    assert_eq!(parents[1].children()[0].id, 11);

    // Float parent -> int child.
    FloatParent::insert(db, NewFloatParent { id: 1, key: 1.0 }).await?;
    IntChild::insert(
        db,
        NewIntChild {
            id: 10,
            author_key: 1,
        },
    )
    .await?;
    let parents = FloatParent::query()
        .include(FloatParent::CHILDREN)
        .fetch_all(db)
        .await?;
    assert_eq!(parents[0].children()[0].id, 10);
    check_float4_keys(db).await?;
    check_temporal_json_array(db).await
}

async fn check_float4_keys(db: &Database) -> relora::Result<()> {
    // Integer parents against a FLOAT4 foreign key: Postgres
    // compares in float8, so 16777217 (i32 or i64) does not
    // match the f32 key 16777216 and the two parents must not
    // merge during deduplication/grouping — in either parent
    // order. (Converting the integer key to f32 first merged
    // them, dropping or misassigning the child depending on
    // which parent came first.)
    F32Child::insert(
        db,
        NewF32Child {
            id: 10,
            author_key: 16_777_216.0,
        },
    )
    .await?;
    I32Parent::insert(db, NewI32Parent { id: 16_777_216 }).await?;
    I32Parent::insert(db, NewI32Parent { id: 16_777_217 }).await?;
    for descending in [false, true] {
        let query = I32Parent::query().include(I32Parent::CHILDREN);
        let parents = if descending {
            query.order_by(I32Parent::ID.desc()).fetch_all(db).await?
        } else {
            query.order_by(I32Parent::ID.asc()).fetch_all(db).await?
        };
        for parent in &parents {
            if parent.model().id == 16_777_216 {
                assert_eq!(parent.children().len(), 1, "descending={descending}");
                assert_eq!(parent.children()[0].id, 10);
            } else {
                assert!(parent.children().is_empty(), "descending={descending}");
            }
        }
    }
    I64Parent::insert(db, NewI64Parent { id: 16_777_216 }).await?;
    I64Parent::insert(db, NewI64Parent { id: 16_777_217 }).await?;
    for descending in [false, true] {
        let query = I64Parent::query().include(I64Parent::CHILDREN);
        let parents = if descending {
            query.order_by(I64Parent::ID.desc()).fetch_all(db).await?
        } else {
            query.order_by(I64Parent::ID.asc()).fetch_all(db).await?
        };
        for parent in &parents {
            if parent.model().id == 16_777_216 {
                assert_eq!(parent.children().len(), 1, "descending={descending}");
                assert_eq!(parent.children()[0].id, 10);
            } else {
                assert!(parent.children().is_empty(), "descending={descending}");
            }
        }
    }

    // Reverse direction: f32 parent against an i64 foreign
    // key. Postgres compares in float8, so the f32 key 2^53
    // matches the i64 key 2^53+1 and grouping must agree;
    // the f32 key 16777216 does not match i64 16777217.
    F32Parent::insert(
        db,
        NewF32Parent {
            id: 1,
            key: 9_007_199_254_740_992.0,
        },
    )
    .await?;
    F32Parent::insert(
        db,
        NewF32Parent {
            id: 2,
            key: 16_777_216.0,
        },
    )
    .await?;
    IntChild::insert(
        db,
        NewIntChild {
            id: 20,
            author_key: 9_007_199_254_740_993,
        },
    )
    .await?;
    IntChild::insert(
        db,
        NewIntChild {
            id: 21,
            author_key: 16_777_217,
        },
    )
    .await?;
    let parents = F32Parent::query()
        .include(F32Parent::CHILDREN)
        .order_by(F32Parent::ID.asc())
        .fetch_all(db)
        .await?;
    assert_eq!(parents[0].children().len(), 1);
    assert_eq!(parents[0].children()[0].id, 20);
    assert!(parents[1].children().is_empty());

    Ok(())
}

async fn check_temporal_json_array(db: &Database) -> relora::Result<()> {
    // Temporal keys: stored at microsecond precision; a
    // hand-held parent carrying sub-microsecond nanoseconds
    // still groups its children, lazy and eager.
    let stamp = Timestamp::new(1_700_000_000, 123_456_000).unwrap();
    let at = Time::new(6, 30, 0, 123_456_000).unwrap();
    TemporalParent::insert(db, NewTemporalParent { id: 1, stamp, at }).await?;
    StampChild::insert(db, NewStampChild { id: 10, stamp }).await?;
    TimeChild::insert(db, NewTimeChild { id: 20, at }).await?;
    let parents = TemporalParent::query()
        .include(TemporalParent::STAMPED)
        .include(TemporalParent::TIMED)
        .fetch_all(db)
        .await?;
    assert_eq!(parents[0].stamped()[0].id, 10);
    assert_eq!(parents[0].timed()[0].id, 20);
    let hand_held = TemporalParent {
        id: 1,
        stamp: Timestamp::new(1_700_000_000, 123_456_789).unwrap(),
        at: Time::new(6, 30, 0, 123_456_789).unwrap(),
    };
    assert_eq!(hand_held.stamped(db).await?.len(), 1);
    assert_eq!(hand_held.timed(db).await?.len(), 1);

    // JSONB numeric equivalence: {"a": 1} parent, {"a": 1.0}
    // child.
    JsonParent::insert(
        db,
        NewJsonParent {
            id: 1,
            doc: serde_json::json!({"a": 1, "b": [2, {"c": 3}]}),
        },
    )
    .await?;
    JsonChild::insert(
        db,
        NewJsonChild {
            id: 10,
            doc: serde_json::json!({"b": [2.0, {"c": 3.0}], "a": 1.0}),
        },
    )
    .await?;
    let parents = JsonParent::query()
        .include(JsonParent::CHILDREN)
        .fetch_all(db)
        .await?;
    assert_eq!(parents[0].children()[0].id, 10);

    // NaN float-array keys.
    ArrayParent::insert(
        db,
        NewArrayParent {
            id: 1,
            keys: vec![f64::NAN, -0.0],
        },
    )
    .await?;
    ArrayChild::insert(
        db,
        NewArrayChild {
            id: 10,
            keys: vec![f64::NAN, 0.0],
        },
    )
    .await?;
    let parents = ArrayParent::query()
        .include(ArrayParent::CHILDREN)
        .fetch_all(db)
        .await?;
    assert_eq!(parents[0].children()[0].id, 10);

    Ok(())
}

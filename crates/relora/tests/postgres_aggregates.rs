//! Phase 4.2 aggregates against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it; CI
//! provides a database): empty-set semantics, exact `i128`
//! `bigint` sums, `avg`/`min`/`max`, count distinct with NULLs,
//! soft-delete scope in every mode, `group_by` + `HAVING`, and
//! aggregates inside a transaction.
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use relora::core::AssertSqlSafe;
use relora::jiff::Timestamp;
use relora::{Database, Model, TextEnum, count};

/// Order status stored as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TextEnum)]
pub enum OrderStatus {
    /// Not yet paid.
    Open,
    /// Paid.
    Paid,
    /// Shipped (the soft-deleted row in this test).
    Shipped,
}

/// Soft-deletable order with one column per aggregate shape.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "relora_p4_agg_orders")]
pub struct Order {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Text-enum status (group key / min / max).
    #[relora(text_enum)]
    pub status: OrderStatus,
    /// `bigint` total (sums past `i64::MAX`).
    pub total: i64,
    /// `integer` quantity (sums to `i64`).
    pub qty: i32,
    /// `double precision` price.
    pub price: f64,
    /// Nullable discount (NULL-skipping counts/sums).
    pub discount: Option<i32>,
    /// Nullable note (NULL group key).
    pub note: Option<String>,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<Timestamp>,
}

const SCHEMA: &[&str] = &[
    "DROP TABLE IF EXISTS relora_p4_agg_orders",
    "CREATE TABLE relora_p4_agg_orders (\
        id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
        status TEXT NOT NULL, \
        total BIGINT NOT NULL, \
        qty INTEGER NOT NULL, \
        price DOUBLE PRECISION NOT NULL, \
        discount INTEGER, \
        note TEXT, \
        deleted_at TIMESTAMPTZ)",
];

fn new_order(
    status: OrderStatus,
    total: i64,
    qty: i32,
    price: f64,
    discount: Option<i32>,
    note: Option<&str>,
) -> NewOrder {
    NewOrder {
        status,
        total,
        qty,
        price,
        discount,
        note: note.map(str::to_owned),
    }
}

#[tokio::test]
async fn aggregates_postgres() {
    let Ok(url) = std::env::var("RELORA_TEST_DATABASE_URL") else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let db = Database::connect(&url).await.unwrap();
    for statement in SCHEMA {
        db.raw_execute(AssertSqlSafe(statement), vec![])
            .await
            .unwrap();
    }
    let result = run(&db).await;
    db.raw_execute(
        AssertSqlSafe("DROP TABLE IF EXISTS relora_p4_agg_orders"),
        vec![],
    )
    .await
    .unwrap();
    db.close().await;
    result.unwrap();
}

async fn run(db: &Database) -> relora::Result<()> {
    empty_checks(db).await?;
    seed(db).await?;
    ungrouped_checks(db).await?;
    grouped_checks(db).await
}

/// Empty table: counts are 0, sum/avg/min/max are None,
/// grouped aggregates have no groups.
async fn empty_checks(db: &Database) -> relora::Result<()> {
    // Empty table: counts are 0, sum/avg/min/max are None,
    // grouped aggregates have no groups.
    assert_eq!(Order::query().count(db).await?, 0);
    assert_eq!(Order::query().count_column(Order::NOTE, db).await?, 0);
    assert_eq!(Order::query().count_distinct(Order::STATUS, db).await?, 0);
    assert_eq!(Order::query().sum(Order::QTY, db).await?, None);
    assert_eq!(Order::query().sum(Order::TOTAL, db).await?, None);
    assert_eq!(Order::query().avg(Order::QTY, db).await?, None);
    assert_eq!(Order::query().min(Order::STATUS, db).await?, None);
    assert_eq!(Order::query().max(Order::TOTAL, db).await?, None);
    assert_eq!(
        Order::query().group_by(Order::STATUS).count(db).await?,
        Vec::<(OrderStatus, u64)>::new()
    );

    Ok(())
}

/// Four live rows plus one that gets soft-deleted.
async fn seed(db: &Database) -> relora::Result<()> {
    Order::insert(
        db,
        new_order(OrderStatus::Paid, i64::MAX, 2, 10.5, Some(5), Some("gift")),
    )
    .await?;
    Order::insert(
        db,
        new_order(OrderStatus::Paid, 1, 4, 20.5, None, Some("gift")),
    )
    .await?;
    Order::insert(
        db,
        new_order(OrderStatus::Open, 100, 6, 30.0, Some(5), None),
    )
    .await?;
    Order::insert(db, new_order(OrderStatus::Open, 300, 8, 40.0, None, None)).await?;
    let shipped = Order::insert(
        db,
        new_order(OrderStatus::Shipped, 50, 1, 1.5, None, Some("fragile")),
    )
    .await?;
    shipped.delete(db).await?;
    Ok(())
}

/// Ungrouped aggregates: soft-delete modes, exact sums,
/// NULL handling, min/max, filters.
async fn ungrouped_checks(db: &Database) -> relora::Result<()> {
    // Soft-delete scope applies to aggregates in every mode.
    assert_eq!(Order::query().count(db).await?, 4);
    assert_eq!(Order::query().with_trashed().count(db).await?, 5);
    assert_eq!(Order::query().only_trashed().count(db).await?, 1);
    assert_eq!(Order::query().sum(Order::QTY, db).await?, Some(20_i64));
    assert_eq!(
        Order::query().with_trashed().sum(Order::QTY, db).await?,
        Some(21_i64)
    );
    assert_eq!(
        Order::query().only_trashed().sum(Order::TOTAL, db).await?,
        Some(50_i128)
    );
    assert!(
        Order::query()
            .only_trashed()
            .min(Order::DELETED_AT, db)
            .await?
            .is_some()
    );

    // Exact bigint sum past i64::MAX, decoded into i128.
    assert_eq!(
        Order::query().sum(Order::TOTAL, db).await?,
        Some(i128::from(i64::MAX) + 401)
    );
    // Float sum/avg and integer avg as f64.
    assert_eq!(Order::query().sum(Order::PRICE, db).await?, Some(101.0));
    assert_eq!(Order::query().avg(Order::QTY, db).await?, Some(5.0));
    assert_eq!(Order::query().avg(Order::PRICE, db).await?, Some(25.25));
    // Nullable numeric column: NULLs skipped, all-NULL is None.
    assert_eq!(Order::query().sum(Order::DISCOUNT, db).await?, Some(10_i64));
    assert_eq!(
        Order::query()
            .filter(Order::DISCOUNT.is_null())
            .sum(Order::DISCOUNT, db)
            .await?,
        None
    );

    // count_column / count_distinct ignore NULLs.
    assert_eq!(Order::query().count_column(Order::NOTE, db).await?, 2);
    assert_eq!(Order::query().count_distinct(Order::NOTE, db).await?, 1);
    assert_eq!(Order::query().count_distinct(Order::DISCOUNT, db).await?, 1);
    assert_eq!(Order::query().count_distinct(Order::STATUS, db).await?, 2);

    // min/max across types, text enum included.
    assert_eq!(Order::query().min(Order::QTY, db).await?, Some(2));
    assert_eq!(Order::query().max(Order::QTY, db).await?, Some(8));
    assert_eq!(
        Order::query().min(Order::STATUS, db).await?,
        Some(OrderStatus::Open)
    );
    assert_eq!(
        Order::query().max(Order::STATUS, db).await?,
        Some(OrderStatus::Paid)
    );
    assert_eq!(
        Order::query().min(Order::NOTE, db).await?,
        Some("gift".to_owned())
    );

    // Filters compose; a filter matching nothing is the empty set.
    assert_eq!(
        Order::query()
            .filter(Order::STATUS.eq(OrderStatus::Paid))
            .sum(Order::QTY, db)
            .await?,
        Some(6_i64)
    );
    assert_eq!(
        Order::query()
            .filter(Order::QTY.gt(1_000))
            .sum(Order::QTY, db)
            .await?,
        None
    );
    assert_eq!(
        Order::query()
            .filter(Order::QTY.gt(1_000))
            .group_by(Order::STATUS)
            .count(db)
            .await?,
        Vec::<(OrderStatus, u64)>::new()
    );

    Ok(())
}

/// Grouped aggregates: ordering, HAVING, NULL keys,
/// soft-delete modes, transaction execution.
async fn grouped_checks(db: &Database) -> relora::Result<()> {
    // Grouped counts/sums, key order by default (enum keys).
    assert_eq!(
        Order::query().group_by(Order::STATUS).count(db).await?,
        vec![(OrderStatus::Open, 2_u64), (OrderStatus::Paid, 2_u64)]
    );
    assert_eq!(
        Order::query()
            .group_by(Order::STATUS)
            .aggregate(Order::QTY.sum())
            .fetch(db)
            .await?,
        vec![
            (OrderStatus::Open, Some(14_i64)),
            (OrderStatus::Paid, Some(6_i64))
        ]
    );
    // Top group by aggregate value.
    assert_eq!(
        Order::query()
            .group_by(Order::STATUS)
            .order_by_value_desc()
            .limit(1)
            .aggregate(Order::QTY.sum())
            .fetch(db)
            .await?,
        vec![(OrderStatus::Open, Some(14_i64))]
    );
    // HAVING on count, on avg, and on an exact i128 sum
    // threshold past i64::MAX.
    assert_eq!(
        Order::query()
            .group_by(Order::STATUS)
            .having(count().gt(2))
            .count(db)
            .await?,
        Vec::<(OrderStatus, u64)>::new()
    );
    assert_eq!(
        Order::query()
            .group_by(Order::STATUS)
            .having(Order::QTY.avg().lt(4.0))
            .count(db)
            .await?,
        vec![(OrderStatus::Paid, 2_u64)]
    );
    assert_eq!(
        Order::query()
            .group_by(Order::STATUS)
            .having(Order::TOTAL.sum().gt(i128::from(i64::MAX)))
            .count(db)
            .await?,
        vec![(OrderStatus::Paid, 2_u64)]
    );
    // NULL group keys form their own group (sorted last on ASC).
    assert_eq!(
        Order::query().group_by(Order::NOTE).count(db).await?,
        vec![(Some("gift".to_owned()), 2_u64), (None, 2_u64)]
    );
    assert_eq!(
        Order::query()
            .group_by(Order::DISCOUNT)
            .aggregate(Order::QTY.sum())
            .fetch(db)
            .await?,
        vec![(Some(5_i32), Some(8_i64)), (None, Some(12_i64))]
    );
    // Grouped soft-delete modes.
    assert_eq!(
        Order::query()
            .with_trashed()
            .group_by(Order::STATUS)
            .count(db)
            .await?,
        vec![
            (OrderStatus::Open, 2_u64),
            (OrderStatus::Paid, 2_u64),
            (OrderStatus::Shipped, 1_u64),
        ]
    );
    assert_eq!(
        Order::query()
            .only_trashed()
            .group_by(Order::STATUS)
            .count(db)
            .await?,
        vec![(OrderStatus::Shipped, 1_u64)]
    );

    // Aggregates run inside a transaction unchanged.
    db.transaction(async |tx| {
        assert_eq!(Order::query().sum(Order::QTY, tx).await?, Some(20_i64));
        assert_eq!(
            Order::query()
                .group_by(Order::STATUS)
                .count(tx)
                .await?
                .len(),
            2
        );
        Ok(())
    })
    .await?;

    grouped_value_order_probe(db).await?;
    Ok(())
}

/// Regression (audit HIGH): grouped `order_by_value` over
/// an `i64` sum orders numerically, not lexicographically
/// over the `::TEXT` decode alias ("9" > "10" as text).
/// Probe rows are isolated by a unique note.
async fn grouped_value_order_probe(db: &Database) -> relora::Result<()> {
    Order::insert(
        db,
        new_order(OrderStatus::Open, 9, 1, 1.0, None, Some("ordering-probe")),
    )
    .await?;
    Order::insert(
        db,
        new_order(OrderStatus::Paid, 10, 1, 1.0, None, Some("ordering-probe")),
    )
    .await?;
    assert_eq!(
        Order::query()
            .filter(Order::NOTE.eq(Some("ordering-probe".to_owned())))
            .group_by(Order::STATUS)
            .order_by_value_desc()
            .aggregate(Order::TOTAL.sum())
            .fetch(db)
            .await?,
        vec![
            (OrderStatus::Paid, Some(10_i128)),
            (OrderStatus::Open, Some(9_i128))
        ]
    );
    assert_eq!(
        Order::query()
            .filter(Order::NOTE.eq(Some("ordering-probe".to_owned())))
            .group_by(Order::STATUS)
            .order_by_value_asc()
            .aggregate(Order::TOTAL.sum())
            .fetch(db)
            .await?,
        vec![
            (OrderStatus::Open, Some(9_i128)),
            (OrderStatus::Paid, Some(10_i128))
        ]
    );
    Ok(())
}

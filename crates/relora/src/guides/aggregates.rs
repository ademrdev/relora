//! # Aggregates
//!
//! Typed aggregates run on the same builder, with the same
//! filters and soft-delete scope (trashed rows excluded by
//! default, including from aggregates): `count_column`,
//! `count_distinct`, `sum`, `avg`, `min`, and `max` terminals,
//! aggregate expressions from column constants
//! (`Order::TOTAL.sum()`), and `group_by` with `HAVING`
//! comparisons. Empty input counts as `0` and sums/averages/
//! extremes as `None`. Result types follow Postgres exactly:
//! `i32` columns sum to `Option<i64>`, `i64` columns to
//! `Option<i128>` (the exact `numeric` sum, never truncated),
//! floats sum and average to `Option<f64>`. Summing a
//! non-numeric column does not compile.
//!
//! ```
//! use relora::{Model, count};
//!
//! #[derive(Model)]
//! #[relora(table = "orders")]
//! pub struct Order {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub status: String,
//!     pub total: i64,
//! }
//!
//! // Grouped aggregate SQL renders with placeholders only:
//! let sql = Order::query()
//!     .filter(Order::STATUS.eq("paid".to_owned()))
//!     .group_by(Order::STATUS)
//!     .having(count().gt(2))
//!     .aggregate(Order::TOTAL.sum())
//!     .to_sql()
//!     .unwrap();
//! assert!(sql.contains("GROUP BY"));
//! assert!(sql.contains("HAVING COUNT(*) > $2"));
//! assert!(!sql.contains("paid"));
//! ```
//!
//! ```compile_fail
//! use relora::Model;
//! # #[derive(Model)]
//! # #[relora(table = "orders")]
//! # pub struct Order {
//! #     #[relora(primary_key, generated)]
//! #     pub id: i64,
//! #     pub status: String,
//! # }
//! // `status` is text: there is no `sum` for it.
//! let _ = Order::STATUS.sum();
//! ```
//!

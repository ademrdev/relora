---
title: Aggregates, joins and streaming
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Aggregates, joins and streaming

Canonical depth: the rustdoc guides for
[aggregates](https://docs.rs/relora/latest/relora/guides/aggregates/index.html)
and [joins](https://docs.rs/relora/latest/relora/guides/joins/index.html).

## Aggregates and `group_by`

Typed terminals on the builder (`count_column`, `count_distinct`,
`sum`, `avg`, `min`, `max`) and aggregate expressions from column
constants (`Order::TOTAL.sum()`, `relora::count()`), with the same
filters and soft-delete scope as row fetches (trashed rows excluded
by default). `group_by(column)` adds `HAVING` comparisons, ordering
by key or value, and limit/offset. Empty input counts as `0`;
`sum`/`avg`/`min`/`max` are `None`. Result types follow Postgres:
`i32` sums to `Option<i64>`, `i64` sums to `Option<i128>` (exact
`numeric`, never truncated), floats sum/average to `Option<f64>`.
Summing a non-numeric column does not compile. On SQLite integer
sums are exact `i64` arithmetic that errors on overflow instead of
widening.

```rust
// Fragment, assuming an `Order` model and a connected `db`.
use relora::count;

let by_status: Vec<(String, u64)> = Order::query()
    .filter(Order::PAID.eq(true))
    .group_by(Order::STATUS)
    .having(count().gt(2))
    .aggregate(count())
    .fetch(&db)
    .await?;
let revenue: Option<i128> = Order::query().sum(Order::TOTAL, &db).await?;
```

Limits: multi-column `GROUP BY`, grouping sets/rollup/cube, and
multiple aggregates per grouped query are deferred (one aggregate
per query; array columns support `count`/`count_distinct` but not
`sum`/`avg`/`min`/`max`).

## Joins

`inner_join` / `left_join` through a declared relation descriptor,
or `inner_join_on` / `left_join_on` with an explicit typed equality
(`User::ID.eq_column(Post::AUTHOR_ID)`) when no relation is
declared; mismatched column types and wrong-direction relations do
not compile. Inner joins fetch `(M, N)` pairs, left joins
`(M, Option<N>)`. Both sides take typed filters and their own
soft-delete scope: `match_filter_right` and the right scope restrict
which right rows *match* (the `ON` clause, so unmatched left rows
survive as `None`), while `filter_right` is a `WHERE` condition and
eliminates unmatched left rows, as in SQL. Self-joins work (sides
aliased `t0`/`t1`); a null join key never matches. One join per
query for now; composing joins with `include` and aggregating joined
pairs are deferred.

```rust
// Fragment, assuming `User`/`Post` models with a posts relation.
let pairs: Vec<(User, Option<Post>)> = User::query()
    .left_join(User::POSTS)
    .match_filter_right(Post::TITLE.contains("rust"))
    .fetch_all(&db)
    .await?;
```

## Streaming

`User::query().fetch_stream(&db)?` returns a boxed
`Stream<Item = Result<User>>` (`relora::Stream` re-exported; poll it
with `futures`/`StreamExt` or `poll_fn`) yielding rows one at a time
with bounded memory instead of collecting a `Vec`. Filters, scope,
ordering, limit/offset, and locking behave as in `fetch_all`;
invalid queries fail eagerly, later failures arrive as one terminal
`Err` item. Works on `Database` and `Transaction` (plus
`raw_fetch_stream`): nothing executes until first poll, delivery is
poll-driven with backpressure (16-row buffer), and early drop
releases the connection (the in-flight statement is not cancelled
server-side; streaming bounds client memory, not server work — no
server-side cursor). Join/aggregate/grouped streaming is deferred;
only plain model queries and raw model streams stream today.

---
title: Limitations, deferred items and type notes
kind: reference
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Limitations, deferred items and type notes

Honest list of what is **not** implemented yet, plus type-system
notes that surprise people. Current state and roadmap live in
`docs/state/current.md`.

## Deferred

- Per-relation ordering/limits/filters, relation counts, and
  including soft-deleted targets in lazy/`include` loading
  (ordering is target primary key ascending; at most eight
  relations per include level, same relation twice at one level
  unsupported).
- Multi-column `GROUP BY`, grouping sets/rollup/cube, and multiple
  aggregates per grouped query (one aggregate per query; array
  columns support `count`/`count_distinct` but not
  `sum`/`avg`/`min`/`max`).
- More than one join per query, composing joins with `include`, and
  aggregating joined pairs.
- Join/aggregate/grouped streaming (only plain model queries and raw
  model streams).
- `NUMERIC`/`Decimal` column support (decode error today; `i64`
  aggregate sums still return exact `i128`).
- Composite primary keys (compile error in the derive and rejected
  in schema manifests).
- Schema-check coverage beyond the approximate mapping in the
  schema-check guide (lengths/precisions, default expressions, check
  constraints, foreign keys, non-unique/composite-unique indexes,
  views).
- MySQL backend (evaluated and deferred: no `RETURNING`,
  non-targeted upsert conflicts, no partial unique indexes,
  non-transactional DDL migrations; ADR 0008).
- SQLite schema-drift checking (`relora check` is Postgres-only) and
  a SQLite transaction-retry helper.

## Type notes

- Column types: timestamps must be `TIMESTAMPTZ` and JSON must be
  `JSONB` (naive `TIMESTAMP` / plain `JSON` are decode errors,
  including for NULL values). Arrays are typed, so empty and
  all-NULL arrays bind correctly. `Vec<u8>` is a single `BYTEA`;
  `Vec<Option<u8>>` is a `BYTEA[]` of one-byte elements / NULL.
- Date/time types come from [jiff](https://docs.rs/jiff),
  re-exported as `relora::jiff`: `jiff::Timestamp` for `TIMESTAMPTZ`
  (including `created_at` / `updated_at` / soft-delete fields),
  `jiff::civil::Date` for `DATE`, and `jiff::civil::Time` for
  `TIME`. Civil `DateTime` (no zone) and zoned datetimes are derive
  errors — convert to `Timestamp` first. Postgres stores microsecond
  precision, so sub-microsecond nanoseconds are floored when
  binding; `infinity` timestamps/dates and `24:00:00` times are
  decode errors, never clamped or wrapped.
- JSONB numbers are arbitrary-precision `numeric` in Postgres, but
  `serde_json::Number` holds only `i64`/`u64`/`f64`: a JSONB number
  that is neither an in-range integer nor exactly representable in
  `f64` rounds to `f64` on decode/bind.
- Prepared statements are cached per connection keyed by SQL text
  plus a trailing parameter-type signature comment (types only,
  never values; visible in `pg_stat_activity`).
- Raw SQL requires an `AssertSqlSafe` assertion (`raw_*` methods, or
  converting to `Sql` for the `Executor` trait); a bare `&str` never
  executes. Rollback-mode test transactions reject asserted raw SQL
  outright, so `COMMIT` cannot break rollback isolation.
- Keyset pagination cursors are unsigned and unencrypted: ordering
  values are readable by anyone holding a cursor, so ordering by a
  `sensitive` column (including a sensitive primary key) is
  rejected. Cursors are bound to their table and ordering, strictly
  shaped, capped at 4 KiB, and depth-capped.

---
title: Backends reference (Postgres and SQLite)
kind: reference
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Backends reference (Postgres and SQLite)

Postgres is the default backend; SQLite is additive behind the
facade's `sqlite` feature (both can be enabled at once; SQLite-only
is `--no-default-features --features sqlite`). The same models,
query builder, Active Record, relations, aggregates, joins,
streaming, bulk/upsert, migrations, and test support work on both,
with SQL generation parameterized by a core `Dialect`.
`relora check` (schema drift) is Postgres-only for now.

## Feature matrix

| Feature | Postgres | SQLite |
| --- | --- | --- |
| Typed builder, Active Record, bulk insert/upsert | ✅ | ✅ |
| Relations, lazy accessors, nested `include` | ✅ | ✅ |
| Aggregates + `group_by`/`HAVING`, joins, streaming | ✅ | ✅ |
| Transactions, savepoints | ✅ (+ retry/timeout) | ✅ (immediate mode) |
| Row locking (`FOR UPDATE`, `SKIP LOCKED`) | ✅ | ❌ explicit error |
| Migrations + CLI | ✅ | ✅ |
| Schema-drift check (`relora check`) | ✅ | ❌ not yet |
| Native arrays | ✅ | ❌ unsupported |
| UUID / JSON types | ✅ native | TEXT-encoded |
| Test support (`relora-test`) | ✅ schema isolation | ✅ in-memory/temp-file |

## Dialect differences

| | Postgres (`relora-postgres`) | SQLite (`relora-sqlite`) |
| --- | --- | --- |
| Placeholders | `$n` | `?` |
| `RETURNING` / upsert | yes / `ON CONFLICT` | yes / `ON CONFLICT` |
| Row locking | `FOR UPDATE`/`FOR SHARE`/`SKIP LOCKED`/`NOWAIT` | explicit `InvalidQuery` error; use `TxOptions::immediate()` |
| Migrations lock | advisory lock | `BEGIN IMMEDIATE` write lock + savepoint per migration |
| Arrays | native typed arrays | unsupported (encode/decode error) |
| Timestamp | `TIMESTAMPTZ` | fixed-width RFC 3339 UTC `TEXT` (sorts chronologically) |
| UUID / JSON | `UUID` / `JSONB` | hyphenated `TEXT` / JSON `TEXT` (equality is spelling-sensitive) |
| Bool / blob | `BOOLEAN` / `BYTEA` | `INTEGER` 0/1 / `BLOB` |
| `ILIKE` | native | `LOWER(...) LIKE LOWER(...)`, ASCII folding only |
| Schema check | `relora check` | not yet (CLI says so) |

SQLite specifics: `foreign_keys = ON` and `case_sensitive_like = ON`
are always applied (so plain `LIKE` matches Postgres case
sensitivity), WAL is on by default for file databases,
`busy_timeout` defaults to 5s (contention surfaces as retryable
`Error::LockTimeout`), and a statement error does not abort the
whole transaction (unlike Postgres) — use savepoints to roll back
just the fallible part. Managed `updated_at` bumps are stamped
client-side. `SUM` over `i64` is exact and overflows as an error
instead of widening; `HAVING` thresholds beyond `i64` compare
approximately. In-memory databases (`Database::in_memory()`,
`SqliteTestDb`) need no service. URL parameters are honored
(`sqlite:app.db?mode=ro` never creates the file; contradictory
options are `InvalidConfig`), pooled connections are reset on
release/acquire so raw pragmas or an open transaction cannot leak to
the next checkout, and `insert_many` is atomic across its column-set
runs on both backends. There is no row-level locking or
`SKIP LOCKED` queue pattern on SQLite: an immediate transaction
excludes all writers database-wide.

Feature gating is real, not just facade-deep: `relora-migrate`,
`relora-test`, and `relora-cli` each have `postgres`/`sqlite`
features (both on by default), and the facade forwards its backend
features to `relora-migrate`, so a SQLite-only build pulls no
Postgres driver or TLS stack anywhere.

MySQL was evaluated and deliberately deferred: no `RETURNING`,
non-targeted upsert conflicts, no partial unique indexes, and
non-transactional DDL. See ADR 0008 in `docs/decisions/`.

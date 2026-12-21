# Runtime CRUD benchmarks

Relora vs SeaORM vs Diesel-async vs raw sqlx on the same Postgres,
same schema, same seeded data, same operations. This crate is
detached from the Relora workspace (own `[workspace]` table,
`publish = false`) and never enters any published crate. All four
libraries are compiled into **one release binary** (stock release
profile: opt-level 3, no LTO) and measured by a custom timing loop
(`src/main.rs`), strictly sequentially, one operation at a time.

```sh
python3 run.py            # throwaway PG cluster + build + 5 rounds
python3 run.py --quick    # smoke test only; numbers not quotable
```

> **Warning — destructive against an existing database.** By
> default `run.py` starts its own throwaway Postgres cluster, which
> is safe. But with `--database-url` (or a `DATABASE_URL` in the
> environment) the harness runs against that database and executes
> `DROP TABLE IF EXISTS posts` / `DROP TABLE IF EXISTS users`,
> recreates those tables, and repeatedly `TRUNCATE`s them. Only
> ever point it at a disposable database with no `users`/`posts`
> tables you care about.

Raw output: `results/raw.json` (per-round medians/means/min/max/
p95, pooled p95, checksums, row-count verifications, machine and
Postgres metadata). `results/runtime.md` is rendered from it by
`run.py`.

## Versions

Pinned exactly in `Cargo.toml` (resolved transitives in
`Cargo.lock`): Relora 0.1.0 (path dependency on the local
workspace), SeaORM 2.0.4, Diesel 2.4.1, diesel-async 0.10.1,
sqlx 0.9.1 (Diesel via its `postgres_backend` feature, as
diesel-async requires; no libpq involved). Postgres is the system PostgreSQL (version recorded in
the results) with **default durability settings** (`fsync=on`,
`synchronous_commit=on`, default `shared_buffers`), listening on
localhost TCP. No tuning was applied to favour any library.

## Schema and seed

```sql
users(id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
      email TEXT NOT NULL UNIQUE, name TEXT NOT NULL, age INTEGER NOT NULL)
posts(id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
      author_id BIGINT NOT NULL REFERENCES users(id),
      title TEXT NOT NULL, body TEXT NOT NULL)
CREATE INDEX posts_author_id_idx ON posts(author_id);
```

Plain models only: no soft-delete, version, or timestamp columns,
so no library does extra managed-column work the others do not.
Deterministic seed, re-applied before every measured block
(`TRUNCATE ... RESTART IDENTITY`, then `generate_series` inserts,
then `ANALYZE`): 10,000 users (`user{g}@bench.io`, age
`18 + g % 50`), 1,000 posts (users 1-100 x 10, 100-char body).

## Operations (identical parameters per iteration index)

| Operation | Semantics | Iters/round |
|---|---|---:|
| `insert_single` | insert one user, `RETURNING` full row | 500 |
| `find_by_pk` | fetch full user row by id (deterministic pseudo-random ids) | 1,000 |
| `filtered_list_limit_100` | `age >= 40 ORDER BY id LIMIT 100`, full rows | 300 |
| `update_by_pk` | `SET age = ? WHERE id = ? RETURNING` full row | 500 |
| `bulk_insert_1000` | one multi-row insert of 1,000 users, `RETURNING` all rows; table truncated (untimed) before each iteration so every batch lands in an empty table | 30 |
| `eager_load_100_users_x_10_posts` | first 100 users by id with their 10 posts each, grouped per user | 200 |
| `aggregate_count` | `COUNT(*)` over users | 1,000 |

Eager loading uses each library's batched (non-N+1) mechanism, 2
queries in every case: Relora `include`, SeaORM `load_many`
loader (not `find_with_related`'s JOIN, whose `LIMIT` would bound
joined rows instead of parents), Diesel `belonging_to` +
`grouped_by`, raw sqlx two queries grouped in memory. Caveat on
the sqlx row: the hand-written sqlx version only *counts* posts
per user in a `HashMap` (asserting 10 each) — it does not build
the per-user `Vec<Post>` grouping the three ORMs return, so it
does strictly less in-memory work and is a floor, not an
equivalent grouping implementation. Bulk insert
uses each library's native multi-row API with returning
(Relora `insert_many`, SeaORM `insert_many().exec_with_returning()`,
Diesel `insert_into().values(&rows).returning()`, sqlx
`QueryBuilder::push_values`).

## Methodology

- **Rounds**: 5 rounds per operation. Loop order is
  operation -> round -> library, with library order rotated each
  round so machine drift is spread across libraries. Reported
  latency is the **median of the per-round medians**; spread is
  (max - min round median) / median. ops/sec = 1e6 / median us
  (bulk: batches/sec).
- **Warmup**: untimed warmup iterations (10% of timed count, 3 for
  bulk) after each reset/seed, same code path and sequence
  numbering, before the timed iterations of that block.
- **Pools**: max 5 / min 1 connections for every library
  (sqlx-based pools for Relora/SeaORM/sqlx, bb8 for
  diesel-async). Execution is sequential, so at most one
  connection is in use; pool checkout is inside the timed region
  for every library.
- **Prepared statements**: each library's default. sqlx (and
  therefore Relora and SeaORM) caches prepared statements per
  connection; diesel-async/tokio-postgres also prepares and caches
  by default. No library was forced into simple-query mode.
- **Statement logging**: SeaORM was connected with
  `sqlx_logging(false)`, disabling its default sqlx statement
  logging (`ConnectOptions` defaults it on at `Info` level). The
  Relora and raw-sqlx pools and diesel-async were left at their
  logging defaults; the harness installs no logger/tracing
  subscriber, so nothing is actually emitted, but the SeaORM
  setting is a deviation from "defaults as shipped" and is
  disclosed rather than assumed away. Its magnitude was not
  measured separately.
- **Verification**: every iteration asserts result shape (row
  counts, ids, group sizes); a checksum over returned ids/ages
  must agree across all four libraries for every
  operation/round, and table row counts are verified after every
  block. A mismatch aborts the run.
- **Reset**: full truncate + re-seed + `ANALYZE` before every
  (operation, library, round) block, so table/index state is
  identical; bulk insert additionally truncates before each
  iteration (untimed, disclosed above).
- **Runtime**: single-threaded Tokio (`current_thread`) for all
  libraries; client and server on the same machine over localhost
  TCP, so numbers include loopback + Postgres execution, not just
  ORM overhead. Insert/update latencies include WAL fsync under
  default durability.

## Caveats

- **Shared VM**: the machine is a shared, CPU-throttled VM
  (visible CPUs exceed the cgroup CPU share; other tenants and
  the agent runtime compete). Absolute numbers are
  machine-and-moment specific; treat small differences (within
  the reported spread) as noise. Relative ordering of large gaps
  is more meaningful than exact ratios.
- One schema, one data size, one concurrency level (1). Nothing
  here measures concurrent throughput, connection-pool behaviour
  under load, or large-result streaming.
- Defaults differ per library in ways not normalised away beyond
  pool size (e.g. statement-cache size, ping-on-checkout); that
  is intentional ("as shipped"), and disclosed rather than tuned.
  The one deliberate non-default beyond pool size is SeaORM's
  `sqlx_logging(false)` (see Methodology).
- Diesel-async talks to Postgres via tokio-postgres; the other
  three via sqlx. Driver differences are part of what is measured.

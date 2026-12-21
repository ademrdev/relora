# Relora

[![crates.io](https://img.shields.io/crates/v/relora.svg)](https://crates.io/crates/relora)
[![docs.rs](https://docs.rs/relora/badge.svg)](https://docs.rs/relora)
[![CI](https://github.com/ademrdev/relora/actions/workflows/ci.yml/badge.svg)](https://github.com/ademrdev/relora/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/crates/l/relora.svg)](#license)
[![MSRV](https://img.shields.io/badge/MSRV-1.100-blue.svg)](#msrv)

**An async-first Rust ORM for Postgres and SQLite.** Thin, SQL-shaped, and
type-safe: plain structs, a typed query builder as the foundation, and
Active Record convenience for simple CRUD. Models are defined once with
`#[derive(Model)]` — no identity map, no dirty tracking, no lazy-loading
proxies, no schema sync.

> **Status: 0.1.1, early development.** The full feature set below is
> implemented and tested against real Postgres and SQLite, but Relora has
> no production track record yet and the API may change before 1.0.
> Evaluate it for new projects; do not bet a critical system on it yet.
> Deferred items are listed honestly under [Deferred](#deferred).

## Why Relora?

- **SQL-shaped and predictable.** The builder generates the SQL you would
  write, with bound parameters; `to_sql()` shows it (Postgres dialect;
  `to_sql_for(Dialect::Sqlite)` for SQLite). No hidden queries:
  relations load only when you call a lazy accessor or `include` them
  (batched, one `IN` query per relation per level — never N+1).
- **Plain structs.** One struct = one table. Generated `NewUser` /
  `UpdateUser` types make insert and partial-update shapes type-safe
  (absent vs `NULL` vs value), with optimistic locking via a `version`
  column and opt-in soft-delete with automatic filtering.
- **Migrations first.** Timestamp-versioned paired `.up.sql` / `.down.sql`
  files, checksum validation, locking, transactional execution, library +
  CLI (`relora migrate …`), and `relora check` schema-drift detection.
  No model-diff generation, no `CREATE TABLE` magic.
- **Real-database testing.** `relora-test` gives per-test schema isolation,
  automatic migrations, factories, and query-count assertions against a
  real database. There is deliberately no mock database.
- **Honest errors.** Typed error enum; database error display never leaks
  parameter or row values.

### How it compares

| | Relora | Diesel | SeaORM |
| --- | --- | --- | --- |
| Async | Async-first (Tokio, on sqlx) | Sync core; async via diesel-async | Async (on sqlx) |
| Model style | Plain structs, derive once | Schema DSL + structs | Entities/ActiveModel, relations as fields (2.0) |
| Query style | Typed builder + Active Record | Typed DSL, strongest compile-time checks | Builder + Active Record |
| Schema source of truth | SQL migrations you write | SQL migrations + generated schema | Entity-first sync / migrations |
| Backends | Postgres, SQLite (MySQL deferred, see below) | Postgres, MySQL, SQLite | Postgres, MySQL, SQLite |
| Maturity | **0.1.1, new — no production track record** | Mature, widely deployed | Mature, large community |

Choose Diesel or SeaORM today if you need MySQL, a large ecosystem, or a
battle-tested track record. Choose Relora if you want a thin async ORM
whose SQL you can predict, plain structs, and strict SQL migrations —
and you are comfortable being an early adopter.

## Install

```toml
[dependencies]
relora = "0.1"            # Postgres (default)
# SQLite only:
# relora = { version = "0.1", default-features = false, features = ["sqlite"] }
# Both backends:
# relora = { version = "0.1", features = ["sqlite"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

CLI: `cargo install relora-cli --version 0.1.1`

## Quickstart (SQLite, no server)

A runnable version of this lives in
[`crates/relora/examples/sqlite_quickstart.rs`](https://github.com/ademrdev/relora/blob/main/crates/relora/examples/sqlite_quickstart.rs):
`cargo run -p relora --features sqlite --example sqlite_quickstart`

```rust
use relora::{AssertSqlSafe, Model};

#[derive(Model, Debug)]
#[relora(table = "users")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct User {
    #[relora(primary_key, generated)]
    pub id: i64,
    #[relora(unique)]
    pub email: String,
    pub age: i32,
}

#[derive(Model, Debug)]
#[relora(table = "posts")]
pub struct Post {
    #[relora(primary_key, generated)]
    pub id: i64,
    pub author_id: i64,
    pub title: String,
}

#[tokio::main]
async fn main() -> relora::Result<()> {
    let db = relora::sqlite::Database::in_memory().await?;
    db.raw_execute(AssertSqlSafe(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, \
         email TEXT NOT NULL UNIQUE, age INTEGER NOT NULL)"), vec![]).await?;
    db.raw_execute(AssertSqlSafe(
        "CREATE TABLE posts (id INTEGER PRIMARY KEY, \
         author_id INTEGER NOT NULL, title TEXT NOT NULL)"), vec![]).await?;

    let ada = User::insert(&db, NewUser {
        email: "ada@example.com".to_owned(), age: 36,
    }).await?;
    Post::insert(&db, NewPost {
        author_id: ada.id,
        title: "Notes on the Analytical Engine".to_owned(),
    }).await?;

    // Typed builder + batched eager loading (no N+1). Calling an
    // accessor that was not included is a compile error.
    let adults = User::query()
        .filter(User::AGE.ge(18))
        .order_by(User::EMAIL.asc())
        .include(User::POSTS)
        .fetch_all(&db)
        .await?;
    for user in &adults {
        println!("{} has {} post(s)", user.email, user.posts().len());
    }
    Ok(())
}
```

In a real project you would create tables with migrations instead of raw
DDL (see below); raw SQL always requires an explicit `AssertSqlSafe`.

## Quickstart (Postgres)

The same models work unchanged; only the connection differs. Tables
must already exist — create them with [migrations](#migrations) first:

```rust
use relora::{Database, Model};

#[derive(Model)]
#[relora(table = "users")]
pub struct User {
    #[relora(primary_key, generated)]
    pub id: i64,
    #[relora(unique)]
    pub email: String,
    pub age: i32,
}

async fn run() -> relora::Result<()> {
    let db = Database::connect("postgres://localhost/app").await?;

    let ada = User::insert(&db, NewUser {
        email: "ada@example.com".to_owned(), age: 36,
    }).await?;

    let adults = User::query()
        .filter(User::AGE.ge(18))
        .order_by(User::EMAIL.asc())
        .fetch_all(&db)
        .await?;
    let same = User::find_by_email(&db, "ada@example.com").await?;
    assert_eq!(same.map(|user| user.id), Some(ada.id));
    assert!(!adults.is_empty());

    // Transaction: commits on `Ok`, rolls back on `Err`.
    db.transaction(async |tx| {
        User::insert(tx, NewUser {
            email: "grace@example.com".to_owned(), age: 85,
        }).await?;
        Ok(())
    }).await
}
```

## Migrations

```sh
relora migrate new create_users        # paired .up.sql / .down.sql
relora migrate run   --database-url "$DATABASE_URL"
relora migrate status
relora migrate revert --steps 1
relora migrate validate
relora check --manifest schema-manifest.json   # schema-drift check (Postgres)
```

Down migrations are required (or an explicit
`-- relora:irreversible <reason>` marker), applied migrations are
checksum-validated, execution is transactional and lock-protected, and
out-of-order or missing applied migrations are hard errors. Embed
migrations in your binary with `relora::migrations!("./migrations")` or
load them from a directory with the `Migrator` API.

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

MySQL was evaluated and deliberately deferred: no `RETURNING`,
non-targeted upsert conflicts, no partial unique indexes, and
non-transactional DDL. See [Backends](#backends) for details.

## Crates

| Crate | Purpose |
| --- | --- |
| [`relora`](https://crates.io/crates/relora) | Facade: derive, builder, Active Record, backends |
| [`relora-core`](https://crates.io/crates/relora-core) | Metadata, SQL generation, errors (no driver) |
| [`relora-macros`](https://crates.io/crates/relora-macros) | `#[derive(Model)]`, `migrations!` |
| [`relora-postgres`](https://crates.io/crates/relora-postgres) | Postgres driver on sqlx |
| [`relora-sqlite`](https://crates.io/crates/relora-sqlite) | SQLite driver on sqlx |
| [`relora-migrate`](https://crates.io/crates/relora-migrate) | Migration runner library |
| [`relora-cli`](https://crates.io/crates/relora-cli) | `relora` CLI binary |
| [`relora-test`](https://crates.io/crates/relora-test) | Real-database test support |

## Relations

Relations are declared on the struct, never as fields;
`foreign_key` is explicit and keys are database column names.
Lazy accessors run one query per call; `include` eager-loads
batched — one `IN` query per relation per level, never N+1 —
and the loaded set is recorded in the type
(`Loaded<User, (UserPosts<(PostComments,)>,)>`), so calling an
accessor that was not included is a compile error. Accessors
come from generated traits (`UserPostsRelation`,
`PostCommentsRelation`) generated next to the model; import
them at call sites in other modules. At most eight relations
per level; including the same relation twice at one level is
unsupported (ambiguous accessor, `Error::InvalidQuery` on
fetch before any query runs, even with no matching parents —
merge nested relations with `.and(..)`). Descriptors are
derive-only and the include-set traits are sealed, so an
included relation cannot be forged. Relation names `table`
and `relations` are reserved (their descriptor constants
would shadow `Model::TABLE` / `Model::RELATIONS`). Key
columns need not share a Rust type across a relation:
grouping canonicalizes keys as Postgres compares them
(int↔float — Postgres compares any float against an integer
in `float8`, so an `i32`/`i64` key of 16777217 does not match
a `REAL` key of 16777216, while an `f32` key of 2^53 does
match a `BIGINT` key of 2^53+1 — microsecond-floored
timestamps/times, JSONB numeric equivalence, NaN float
arrays), and a fetched row matching no parent is an error,
never silently dropped. Text keys group by exact string, so
avoid `char(n)` (`BPCHAR` equality ignores trailing spaces)
and nondeterministic-collation columns as relation keys: a
row Postgres matched only under that looser equality surfaces
as the unmatched-row error instead of grouping.
Included and lazy rows are ordered by target primary key and
soft-deleted targets are excluded; per-relation
ordering/limits/filters and relation counts are deferred.

```rust
use relora::jiff::Timestamp; // TIMESTAMPTZ (see Notes)
use relora::{Database, Model};

#[derive(Model)]
#[relora(table = "users")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct User {
    #[relora(primary_key, generated)]
    pub id: i64,
    #[relora(created_at)]
    pub created_at: Timestamp,
}

#[derive(Model)]
#[relora(table = "posts")]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
#[relora(has_many(name = "comments", target = Comment, foreign_key = "post_id"))]
pub struct Post {
    #[relora(primary_key, generated)]
    pub id: i64,
    pub author_id: i64,
}

#[derive(Model)]
#[relora(table = "comments")]
pub struct Comment {
    #[relora(primary_key, generated)]
    pub id: i64,
    pub post_id: i64,
}

async fn run(db: &Database) -> relora::Result<()> {
    // Eager, nested: three queries total, however many users.
    let users = User::query()
        .include(User::POSTS.then(Post::COMMENTS))
        .fetch_all(db)
        .await?;
    for user in &users {
        let comments: usize =
            user.posts().iter().map(|post| post.comments().len()).sum();
        println!("{} posts, {comments} comments", user.posts().len());
    }

    // Lazy: one query for this one user; `Vec<Loaded<Post>>`.
    if let Some(user) = users.first() {
        let posts = user.model().posts(db).await?;
        println!("{} posts lazily", posts.len());
    }
    Ok(())
}
```

## Phase 4: transactions, aggregates, joins, schema check, streaming

**Transaction retry and timeout.** `db.transaction_retry(retry, f)`
(and `transaction_with_retry(options, retry, f)` to also set
`TxOptions`) retries the *whole* transaction only on
serialization failure (SQLSTATE 40001) or deadlock (40P01) —
including when the error surfaces at `COMMIT` — with bounded
attempts and exponential backoff with jitter
(`relora::postgres::RetryOptions`; default 5 attempts total,
10ms initial backoff doubling to a 1s cap, hard caps
100 attempts / 60s backoff). No other error retries. The closure is
`AsyncFnMut` and may run several times with a fresh
transaction each attempt: re-read state inside it, and keep
non-transactional side effects idempotent or defer them until
it returns `Ok`. `TxOptions::statement_timeout` applies a
per-transaction timeout via `SET LOCAL statement_timeout`
(overrides the pool-level `DatabaseOptions::statement_timeout`
for that transaction only; zero is rejected, sub-millisecond
rounds up to 1ms; exceeding it is `Error::QueryTimeout`).
Catching a statement error inside a transaction and
returning `Ok` does not commit: any statement error aborts
the transaction in Postgres, so commit rolls back and
returns the original error (a caught 40001/40P01 therefore
still retries). Recover inside a transaction with
`tx.savepoint(...)`, which rolls back to before the error
and restores the outer transaction. *Caught* cancellation
is handled the same way: a statement future dropped
mid-flight inside a transaction (client-side timeout,
`select!` loss) and then `Ok` does not commit — commit
rolls back with the new `Error::UnknownOutcome` (or the
statement's actual error when it is drained, e.g. from a
stream), because the statement may still fail server-side
and abort the transaction. That is conservative: a
statement that in fact succeeded server-side also rolls
back. Inside a savepoint it is savepoint-scoped (the
outer transaction recovers); cancelling the savepoint
future itself poisons the whole transaction.
`UnknownOutcome` does not auto-retry (its cause is
unknown). Cancellation: dropping/aborting a transaction
rolls it back and never commits partial work, but
cancelling mid-statement does not interrupt the statement
server-side (sqlx sends no cancel request) — that pooled
connection stays busy until the statement finishes, so a
`statement_timeout` is recommended where cancellation is
expected. Cancellation racing `COMMIT` itself is
unknowable (it may have committed); reconcile with
idempotency keys.

**Aggregates and `group_by`.** Typed terminals on the builder
(`count_column`, `count_distinct`, `sum`, `avg`, `min`, `max`)
and aggregate expressions from column constants
(`Order::TOTAL.sum()`, `relora::count()`), with the same
filters and soft-delete scope as row fetches (trashed rows
excluded by default). `group_by(column)` adds `HAVING`
comparisons, ordering by key or value, and limit/offset.
Empty input counts as `0`; `sum`/`avg`/`min`/`max` are `None`.
Result types follow Postgres: `i32` sums to `Option<i64>`,
`i64` sums to `Option<i128>` (exact `numeric`, never
truncated), floats sum/average to `Option<f64>` (`avg` is an
`f64` approximation of the exact average). Summing a
non-numeric column does not compile.

```rust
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

**Joins.** `inner_join` / `left_join` through a declared
relation descriptor, or `inner_join_on` / `left_join_on` with
an explicit typed equality (`User::ID.eq_column(Post::AUTHOR_ID)`)
when no relation is declared; mismatched column types and
wrong-direction relations do not compile. Inner joins fetch
`(M, N)` pairs, left joins `(M, Option<N>)`. Both sides take
typed filters and their own soft-delete scope:
`match_filter_right` and the right scope restrict which right
rows *match* (the `ON` clause, so unmatched left rows survive
as `None`), while `filter_right` is a `WHERE` condition and
eliminates unmatched left rows, as in SQL. Self-joins work
(sides aliased `t0`/`t1`); a null join key never matches.
One join per query for now (see Deferred).

```rust
let pairs: Vec<(User, Option<Post>)> = User::query()
    .left_join(User::POSTS)
    .match_filter_right(Post::TITLE.contains("rust"))
    .fetch_all(&db)
    .await?;
```

**Schema-drift checking (`relora check`).** Compile-time
types do not check structs against the live database, and the
CLI cannot know your Rust models, so the expected schema
travels as a JSON manifest built from model metadata:

```rust
let manifest = relora::SchemaManifest::builder()
    .model::<User>()
    .model::<Post>()
    .build()?;
std::fs::write("schema-manifest.json", manifest.to_json())?;
```

```text
relora check --manifest schema-manifest.json --database-url "$DATABASE_URL"
# options: --schema <name> (default public; search_path is not
# consulted), --format text|json. Exit 0 = no error-severity
# drift, 1 = drift found, 2 = the check itself failed.
```

`relora::check_schema(&db, &manifest, "public")` is the
library form. The check is approximate by design: it verifies
tables, columns, nullability, primary keys, single-column
uniqueness (valid, non-partial, non-expression unique index),
and mapped types (`TIMESTAMPTZ`/`JSONB` only, as on decode;
domain types resolve recursively to their base type,
including domain `NOT NULL`/defaults; default *presence* is
checked for `#[relora(default)]`/`generated` columns but
default expressions are not compared; lengths/precisions,
check constraints, foreign keys, and non-unique indexes are
not checked; custom-typed columns skip the type check;
views are not introspected, so a model mapped to a view
reports as a missing table). Drift that breaks model
inserts — an extra `NOT NULL` column with no default, or a
missing generated/default on a `NOT NULL` column — is
error-severity (exit `1`); other extra-column/default drift
is a warning.

**Streaming.** `User::query().fetch_stream(&db)?` returns a
boxed `Stream<Item = Result<User>>` (`relora::Stream`
re-exported; poll it with `futures`/`StreamExt` or
`poll_fn`) yielding rows one at a time with bounded memory
instead of collecting a `Vec`. Filters, scope, ordering,
limit/offset, and locking behave as in `fetch_all`; invalid
queries fail eagerly, later failures arrive as one terminal
`Err` item. Works on `Database` and `Transaction` (plus
`raw_fetch_stream`): nothing executes until first poll,
delivery is poll-driven with backpressure (16-row buffer),
and early drop releases the connection (the in-flight
statement is not cancelled server-side; streaming bounds
client memory, not server work — no server-side cursor).
If the producer task dies mid-stream, the consumer gets a
terminal `Err` item rather than a clean-looking end over a
truncated result.

## Backends

Postgres is the default backend; SQLite is additive behind the
facade's `sqlite` feature (both can be enabled at once;
SQLite-only is `--no-default-features --features sqlite`).
The same models, query builder, Active Record, relations,
aggregates, joins, streaming, bulk/upsert, migrations, and
test support work on both, with SQL generation parameterized
by a core `Dialect`. `relora check` (schema drift) is
Postgres-only for now.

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

SQLite specifics: `foreign_keys = ON` and
`case_sensitive_like = ON` are always applied (so plain `LIKE`
matches Postgres case sensitivity), WAL is on by default for
file databases, `busy_timeout` defaults to 5s (contention
surfaces as retryable `Error::LockTimeout`), and a statement
error does not abort the whole transaction (unlike Postgres) —
use savepoints to roll back just the fallible part. Managed
`updated_at` bumps are stamped client-side. `SUM` over `i64`
is exact and overflows as an error instead of widening;
`HAVING` thresholds beyond `i64` compare approximately.
In-memory databases (`Database::in_memory()`,
`SqliteTestDb`) need no service and are what the parity tests
run against. URL parameters are honored
(`sqlite:app.db?mode=ro` never creates the file; contradictory
options are `InvalidConfig`), pooled connections are reset on
release/acquire so raw pragmas or an open transaction cannot
leak to the next checkout, and `insert_many` is atomic across
its column-set runs on both backends. There is no row-level
locking or `SKIP LOCKED` queue pattern on SQLite: an immediate
transaction excludes all writers database-wide.

Feature gating is real, not just facade-deep: `relora-migrate`,
`relora-test`, and `relora-cli` each have `postgres`/`sqlite`
features (both on by default), and the facade forwards its
backend features to `relora-migrate`, so a SQLite-only build
pulls no Postgres driver or TLS stack anywhere. `relora
migrate status`/`validate` open SQLite read-only — they never
create the file or convert its journal mode. Table-rebuild
migrations that other tables reference need
`MigratorOptions::sqlite_disable_foreign_keys` (FK enforcement
off before `BEGIN`, `foreign_key_check` after each migration);
transaction-control statements (`COMMIT`, `BEGIN`, …) inside a
SQLite migration are rejected before anything executes.

MySQL was evaluated in Phase 5 and deliberately **not**
implemented yet: it has no `RETURNING` (Active Record and
bulk/upsert would need write-then-read redesign), upsert
conflict targeting is not column-specific, there are no
partial unique indexes for soft-delete uniqueness, and DDL
implicitly commits so migrations cannot be transactional.
See the roadmap.

## Benchmarks

Measured against SeaORM 2.0.4 and Diesel 2.4.1 on a shared VM
(absolute times are not portable; see the report for caveats).
Compile time is synchronous Diesel; runtime is diesel-async
(via tokio-postgres), so runtime numbers say nothing about
synchronous Diesel's latency. Relora had the fastest incremental
rebuilds (touch one model file: SeaORM in its classic entity
format without rustls approximately 2.4–4.4x slower,
Diesel 2.4–2.7x slower;
SeaORM's dense `#[sea_orm::model]` format rebuilds slower still)
and comparable single-row/bulk CRUD latency on Postgres, but the
slowest eager loading and filtered list, and slower clean builds
than Diesel. Eager loading was ~2x diesel-async originally;
after an optimization pass, a same-day re-run (competitors
re-measured in the same sessions, but very wide round spreads
and a different recorded host, so absolutes are not comparable
across sessions) observed ~1.4x diesel-async and roughly
SeaORM's level, still slowest by median — consistent with a
narrower gap, by an amount that noisy data cannot pin down. Full methodology, tables, and raw data:
[BENCHMARKS.md](https://github.com/ademrdev/relora/blob/main/BENCHMARKS.md).

## Deferred

Honest list of what is **not** implemented yet:

- Per-relation ordering/limits/filters, relation counts, and
  including soft-deleted targets in lazy/`include` loading
  (ordering is target primary key ascending; at most eight
  relations per include level, same relation twice at one
  level unsupported).
- Multi-column `GROUP BY`, grouping sets/rollup/cube, and
  multiple aggregates per grouped query (one aggregate per
  query; array columns support `count`/`count_distinct`
  but not `sum`/`avg`/`min`/`max`).
- More than one join per query, composing joins with
  `include`, and aggregating joined pairs.
- Join/aggregate/grouped streaming (only plain model queries
  and raw model streams).
- `NUMERIC`/`Decimal` column support (decode error today;
  `i64` aggregate sums still return exact `i128`).
- Composite primary keys (compile error in the derive and
  rejected in schema manifests).
- Schema-check coverage beyond the approximate mapping
  above (lengths/precisions, default expressions, check
  constraints, foreign keys, non-unique/composite-unique
  indexes, views).
- MySQL backend (evaluated in Phase 5, deferred: no
  `RETURNING`, non-targeted upsert conflicts, no partial
  unique indexes, non-transactional DDL migrations).
- SQLite schema-drift checking (`relora check` is
  Postgres-only) and a SQLite transaction-retry helper.

## Testing

No mock database: add `relora-test` under `[dev-dependencies]`
and point `RELORA_TEST_DATABASE_URL` at a real Postgres whose
database name has a `test` token (a segment equal to `test`,
starting with `test_`, or ending with `_test` — `latest_production`
is refused; `DATABASE_URL` is never consulted). Each test gets an
isolated schema (the pool's whole `search_path`, no `public`
fallback) with migrations applied, factories for valid rows,
rollback/truncate isolation, and query-count assertions:

```rust
let test_db = relora_test::TestDb::builder()
    .setup_with_migrations(&migrator)
    .await?;
let user = User::create(&test_db, seq.next()).await?; // Factory
test_db.cleanup().await?;
```

For SQLite, `relora_test::SqliteTestDb` needs no service:
private in-memory isolation by default, unique temp-file or
guarded path modes, DDL/migrations setup, rollback/truncate
isolation, and the same recording executor.

## Design

- **Async-first, Tokio-only**, Postgres and SQLite built on
  [sqlx](https://github.com/transact-rs/sqlx); MySQL evaluated
  and deferred (see Backends).
- **Hybrid API**: type-safe query builder (`User::query().filter(User::AGE.gt(18))`)
  with Active Record convenience (`User::find(&db, 1).await?`) on top.
- **Plain structs**: no identity map, no dirty tracking, no lazy-loading
  proxies. Relations are methods, loaded explicitly; eager loading is
  batched and nestable.
- **Generated insert/update types**: `NewUser` for inserts, `UpdateUser`
  for partial updates (absent vs NULL vs value), optimistic locking via a
  `version` column.
- **Soft-delete opt-in** with automatic filtering and
  `with_trashed()` / `only_trashed()` escapes.
- **Migrations first, SQL runner only**: timestamp-versioned paired
  `.up.sql` / `.down.sql` files, checksum validation, advisory locking,
  transactional execution, library + CLI. No model-diff generation.
- **No mock database**: `relora-test` makes real-database tests painless
  (automatic migrations, per-test rollback, factories, query-count
  assertions).

## Notes

- Column types: timestamps must be `TIMESTAMPTZ` and JSON must be
  `JSONB` (naive `TIMESTAMP` / plain `JSON` are decode errors,
  including for NULL values). Arrays are typed, so empty and
  all-NULL arrays bind correctly. `Vec<u8>` is a single `BYTEA`;
  `Vec<Option<u8>>` is a `BYTEA[]` of one-byte elements / NULL.
- Date/time types come from [jiff](https://docs.rs/jiff),
  re-exported as `relora::jiff`: `jiff::Timestamp` for
  `TIMESTAMPTZ` (including `created_at` / `updated_at` /
  soft-delete fields), `jiff::civil::Date` for `DATE`, and
  `jiff::civil::Time` for `TIME`. Civil `DateTime` (no zone) and
  zoned datetimes are derive errors — convert to `Timestamp`
  first. Postgres stores microsecond precision, so
  sub-microsecond nanoseconds are floored when binding;
  `infinity` timestamps/dates and `24:00:00` times are decode
  errors (no jiff representation, sanitized detail preserved),
  never clamped or wrapped, and jiff values earlier than
  Postgres's 4713 BC bound are encode errors before sending.
  Finite timestamps outside jiff's instant range
  (`Timestamp::MIN` = `-009999-01-02T01:59:59Z` to
  `Timestamp::MAX` = `9999-12-30T22:00:00.999999999Z`) are
  likewise decode errors.
- JSONB numbers are arbitrary-precision `numeric` in
  Postgres, but `serde_json::Number` holds only
  `i64`/`u64`/`f64`: a JSONB number that is neither an
  in-range integer nor exactly representable in `f64` (for
  example `1.00000000000000001`) rounds to `f64` on
  decode/bind and cannot be distinguished from the rounded
  value, including when used as a relation key.
- Prepared statements are cached per connection keyed by SQL
  text plus a trailing `/*relora:params=...*/` parameter-type
  signature comment (types only, never values; visible in
  `pg_stat_activity`). The same SQL bound with different
  parameter types therefore prepares one statement per type
  signature instead of colliding in sqlx's SQL-only cache.
- Raw SQL requires an `AssertSqlSafe` assertion (`raw_*` methods,
  or converting to `Sql` for the `Executor` trait); a bare `&str`
  never executes. `Sql` carries provenance (generated vs
  asserted): rollback-mode test transactions reject asserted raw
  SQL outright, so `COMMIT` cannot break rollback isolation.
- Keyset pagination cursors are unsigned and unencrypted:
  ordering values are readable by anyone holding a cursor, so
  ordering by a `sensitive` column (including a sensitive
  primary key) is rejected. Cursors are bound to their table and
  ordering, strictly shaped, capped at 4 KiB, and depth-capped
  (deeply nested forged cursors are `InvalidQuery`, never a
  stack overflow; NULL array elements round-trip).
- `relora-test` isolation is schema-scoped: session state is
  reset on every pool acquire; truncate has no `CASCADE` and
  refuses partition/inheritance trees that cross the schema
  boundary; cleanup refuses when objects outside the schema
  depend on objects inside it (including cross-schema
  partition/inheritance links) and locks every lockable
  relation before checking. One documented limit: Postgres
  cannot lock sequences, types, or functions, so concurrent DDL
  in another schema that newly references one of those during
  cleanup could still be cascaded — do not run DDL referencing
  the test schema concurrently with cleanup (see the
  `TestDb::cleanup` docs for the exact guarantee).

## Roadmap

1. Phase 0 — Scaffold ✅
2. Phase 1 — Migrations (`relora-migrate` + `relora-cli`) ✅
3. Phase 2 — Core + Postgres CRUD ✅ (incl. `relora-test`)
4. Phase 3 — Relations and eager loading ✅ (declarations, lazy
   accessors, `include` + nested includes; per-relation
   ordering/limits/filters and counts deferred)
5. Phase 4 — Transactions polish (retry/timeout), aggregates,
   joins, schema check, streaming ✅
6. Phase 5 — SQLite backend + MySQL evaluation ✅ (MySQL
   deferred, see Backends)

## MSRV

Rust 1.100 (latest stable policy).

## Contributing

Issues, discussions, and pull requests are welcome — see
[CONTRIBUTING.md](https://github.com/ademrdev/relora/blob/main/CONTRIBUTING.md), [SUPPORT.md](https://github.com/ademrdev/relora/blob/main/SUPPORT.md), and our
[Code of Conduct](https://github.com/ademrdev/relora/blob/main/CODE_OF_CONDUCT.md). Security reports go through the
private process in [SECURITY.md](https://github.com/ademrdev/relora/blob/main/SECURITY.md), never public issues.

## License

Dual-licensed under MIT or Apache-2.0, at your option.

Copyright (c) 2026 Ade M Ramdani

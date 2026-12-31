# Relora

[![crates.io](https://img.shields.io/crates/v/relora.svg)](https://crates.io/crates/relora)
[![docs.rs](https://docs.rs/relora/badge.svg)](https://docs.rs/relora)
[![CI](https://github.com/ademrdev/relora/actions/workflows/ci.yml/badge.svg)](https://github.com/ademrdev/relora/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/crates/l/relora.svg)](#license)
[![MSRV](https://img.shields.io/badge/MSRV-1.100-blue.svg)](#msrv)

**An async-first Rust ORM for Postgres and SQLite.** Thin, SQL-shaped,
and type-safe: plain structs, a typed query builder as the foundation,
and Active Record convenience for simple CRUD. Models are defined once
with `#[derive(Model)]` — no identity map, no dirty tracking, no
lazy-loading proxies, no schema sync.

> **Status: 0.1.1, early development.** The feature set below is
> implemented and tested against real Postgres and SQLite, but Relora
> has no production track record yet and the API may change before
> 1.0. Evaluate it for new projects; do not bet a critical system on
> it yet. Known limits are listed honestly in
> [docs/reference/limitations.md](docs/reference/limitations.md).

## Why Relora?

- **SQL-shaped and predictable.** The builder generates the SQL you
  would write, with bound parameters; `to_sql()` shows it. No hidden
  queries: relations load only when you call a lazy accessor or
  `include` them (batched, one `IN` query per relation per level —
  never N+1).
- **Plain structs.** One struct = one table. Generated `NewUser` /
  `UpdateUser` types make insert and partial-update shapes type-safe
  (absent vs `NULL` vs value), with optimistic locking via a
  `version` column and opt-in soft-delete with automatic filtering.
- **Migrations first.** Timestamp-versioned paired `.up.sql` /
  `.down.sql` files, checksum validation, locking, transactional
  execution, library + CLI (`relora migrate …`), and `relora check`
  schema-drift detection. No model-diff generation, no
  `CREATE TABLE` magic.
- **Real-database testing.** `relora-test` gives per-test schema
  isolation, automatic migrations, factories, and query-count
  assertions against a real database. There is deliberately no mock
  database.
- **Honest errors.** Typed error enum; database error display never
  leaks parameter or row values.

## Install

| You want | Cargo.toml |
| --- | --- |
| Postgres (default) | `relora = "0.1"` |
| SQLite only | `relora = { version = "0.1", default-features = false, features = ["sqlite"] }` |
| Both backends | `relora = { version = "0.1", features = ["sqlite"] }` |

```toml
[dependencies]
relora = "0.1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

CLI: `cargo install relora-cli --version 0.1.1`

## Quickstart (SQLite, no server)

A runnable version lives in
[`crates/relora/examples/sqlite_quickstart.rs`](crates/relora/examples/sqlite_quickstart.rs):
`cargo run -p relora --features sqlite --example sqlite_quickstart`

The tables below are created inline with raw DDL **for demo purposes
only**, so the example runs with no setup. Real projects create
tables with paired migration files — see
[Migrations and the CLI](docs/guides/migrations.md).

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
    // Demo-only DDL so this snippet runs standalone; real projects
    // use paired migrations, never inline CREATE TABLE.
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

That inline DDL is the demo shortcut, not the workflow: in a real
project tables come from
[paired migrations](docs/guides/migrations.md), and raw SQL always
requires an explicit `AssertSqlSafe`.

## Quickstart (Postgres)

The same models work unchanged; only the connection differs. Tables
must already exist — create them with migrations first:

```rust
// Fragment: models as above, Postgres default feature.
let db = relora::Database::connect("postgres://localhost/app").await?;
let ada = User::insert(&db, NewUser {
    email: "ada@example.com".to_owned(), age: 36,
}).await?;
let same = User::find_by_email(&db, "ada@example.com").await?;
```

## Core concepts

**Models.** One struct, one table, derive once. Field attributes
cover `primary_key`, `generated`, `unique`, `column`, `default`,
`created_at`/`updated_at`, `soft_delete`, `version`, `sensitive`,
`skip` and `text_enum`; relations are struct-level declarations.
→ [Models, CRUD and queries](docs/guides/models-and-queries.md)

**Queries.** A typed builder (`User::query().filter(User::AGE.gt(18))`)
with Active Record convenience (`User::find(&db, 1).await?`) on top.
Parameters are always bound; `to_sql()` renders placeholder SQL
without a database.
→ [Models, CRUD and queries](docs/guides/models-and-queries.md)

**Relations.** Declared on the struct, loaded explicitly: lazy
accessors for one parent, batched `include` for lists, nested
includes included. Forgetting `include` is a compile error, not an
N+1. → [Relations and eager loading](docs/guides/relations.md)

**Migrations.** Paired SQL files you write, run explicitly:

```sh
relora migrate new create_users
relora migrate run --database-url "$DATABASE_URL"
relora migrate status
relora check --manifest schema-manifest.json   # schema-drift check
```

→ [Migrations and the CLI](docs/guides/migrations.md) ·
[Schema-drift checking](docs/guides/schema-check.md)

**Transactions.** Closure transactions commit on `Ok`, roll back on
`Err`, with savepoints, bounded whole-transaction retry on
serialization failure/deadlock, and per-transaction statement
timeouts on Postgres.
→ [Transactions, retry and timeouts](docs/guides/transactions.md)

**Aggregates, joins, streaming.** Typed aggregates with
`group_by`/`HAVING`, one typed join per query, and bounded-memory
streaming fetch.
→ [Aggregates, joins and streaming](docs/guides/aggregates-joins-streaming.md)

**Testing.** No mock database: `relora-test` isolates each test in a
real Postgres schema or a private SQLite database, with migrations,
factories and query-count assertions.
→ [Testing with relora-test](docs/guides/testing.md)

## How it compares

| | Relora | Diesel | SeaORM |
| --- | --- | --- | --- |
| Async | Async-first (Tokio, on sqlx) | Sync core; async via diesel-async | Async (on sqlx) |
| Model style | Plain structs, derive once | Schema DSL + structs | Entities/ActiveModel, relations as fields (2.0) |
| Query style | Typed builder + Active Record | Typed DSL, strongest compile-time checks | Builder + Active Record |
| Schema source of truth | SQL migrations you write | SQL migrations + generated schema | Entity-first sync / migrations |
| Backends | Postgres, SQLite (MySQL deferred) | Postgres, MySQL, SQLite | Postgres, MySQL, SQLite |
| Maturity | **0.1.1, new — no production track record** | Mature, widely deployed | Mature, large community |

**When not to choose Relora:** you need MySQL, a large ecosystem, a
battle-tested track record, composite primary keys, or `NUMERIC`
columns today. Choose Diesel or SeaORM. Choose Relora if you want a
thin async ORM whose SQL you can predict, plain structs, and strict
SQL migrations — and you are comfortable being an early adopter.
Benchmarks, with methodology and caveats: [BENCHMARKS.md](BENCHMARKS.md).

## Documentation

- API reference: [docs.rs/relora](https://docs.rs/relora)
- Guides: [models & queries](docs/guides/models-and-queries.md) ·
  [relations](docs/guides/relations.md) ·
  [migrations](docs/guides/migrations.md) ·
  [transactions](docs/guides/transactions.md) ·
  [aggregates, joins, streaming](docs/guides/aggregates-joins-streaming.md) ·
  [schema check](docs/guides/schema-check.md) ·
  [testing](docs/guides/testing.md)
- Reference: [backends](docs/reference/backends.md) ·
  [limitations](docs/reference/limitations.md)
- Using Relora with an AI assistant? Point it at
  [`llms.txt`](https://raw.githubusercontent.com/ademrdev/relora/main/llms.txt)
  (index) or
  [`llms-full.txt`](https://raw.githubusercontent.com/ademrdev/relora/main/llms-full.txt)
  (complete usage manual).
- Changelog: [CHANGELOG.md](CHANGELOG.md)

Crates: `relora` (facade — start here), `relora-core`,
`relora-macros`, `relora-postgres`, `relora-sqlite`,
`relora-migrate`, `relora-cli`, `relora-test`, all on crates.io and
versioned in lockstep.

## MSRV

Rust 1.100 (latest stable policy).

## Contributing

Issues, discussions, and pull requests are welcome — see
[CONTRIBUTING.md](CONTRIBUTING.md), [SUPPORT.md](SUPPORT.md), and our
[Code of Conduct](CODE_OF_CONDUCT.md). Security reports go through the
private process in [SECURITY.md](SECURITY.md), never public issues.

## License

Dual-licensed under MIT or Apache-2.0, at your option.

Copyright (c) 2026 Ade M Ramdani

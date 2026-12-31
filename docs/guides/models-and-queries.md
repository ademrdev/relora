---
title: Models, CRUD and queries
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Models, CRUD and queries

How to define models and run everyday queries with Relora. This guide
is also a source for `llms-full.txt`; keep snippets accurate and, where
they are complete programs, compile-tested as examples or doctests.

## Install

```toml
[dependencies]
relora = "0.1"            # Postgres (default feature)
# SQLite only:
# relora = { version = "0.1", default-features = false, features = ["sqlite"] }
# Both backends:
# relora = { version = "0.1", features = ["sqlite"] }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

The current release is 0.1.2, early development with no production
track record; the API may change before 1.0. MSRV is Rust 1.100
(latest-stable policy). Backends are Postgres and SQLite only; MySQL
was evaluated and deliberately deferred (ADR 0008).

## Define a model

One plain struct is one table. Relations are declarations on the
struct, never fields. The derive generates column constants
(`User::EMAIL`), `NewUser`/`UpdateUser` companion types, Active
Record methods, `find_by_<field>` for unique columns, and relation
descriptors.

```rust
use relora::Model;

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
```

The table name defaults to the pluralized `snake_case` struct name;
`#[relora(table = "...")]` overrides it. Exactly one field must be
`#[relora(primary_key)]`; composite primary keys are not supported.

### Derive attributes

Struct attributes:

| Attribute | Meaning |
| --- | --- |
| `table = "name"` | Table name override |
| `has_many(name = "...", target = T, foreign_key = "col")` | One-to-many relation |
| `has_one(target = T, foreign_key = "col")` | One-to-one relation |
| `belongs_to(name = "...", target = T, foreign_key = "col")` | Many-to-one relation |
| `crate = "path"` | Crate path generated code refers to (default `::relora`) |

For relations, `foreign_key` is required and explicit, `name` defaults
to the `snake_case` target name (pluralized for `has_many`), and
`local_key` defaults to the primary-key column of the table it lives
on. Keys are database column names.

Field attributes:

| Attribute | Meaning |
| --- | --- |
| `primary_key` | The primary key (exactly one) |
| `generated` | Database-generated (excluded from `NewX`, read back on insert) |
| `unique` | Unique column; generates `find_by_<field>` |
| `column = "name"` | Column name override |
| `default` | Database default; optional in `NewX` |
| `created_at` / `updated_at` | Managed timestamps (`jiff::Timestamp`) |
| `soft_delete` | Soft-delete timestamp; queries filter trashed rows |
| `version` | Optimistic-locking version column |
| `sensitive` | Redacted in errors/logs; rejected in cursor ordering |
| `skip` | Not a column |
| `text_enum` | Field type is a `#[derive(TextEnum)]` enum stored as text |

`#[derive(TextEnum)]` maps a unit-variant enum to stored text
(`snake_case` variant name, overridable per variant with
`#[relora(rename = "...")]`).

## Connect

Postgres is the default backend; the same model code runs unchanged
on SQLite, only the connection differs. Tables must already exist —
create them with migrations (see the migrations guide), never schema
sync: Relora does not create or alter tables from models.

```rust
// Fragment: Postgres (default feature).
let db = relora::Database::connect("postgres://localhost/app").await?;

// Fragment: SQLite (sqlite feature), in-memory, no server.
let db = relora::sqlite::Database::in_memory().await?;
```

## Insert, find, update, delete

Inserts take the generated `NewX` type, which contains exactly the
fields you must supply. Partial updates take `UpdateX`, which
distinguishes absent (leave unchanged) from `NULL` from a value.

```rust
// Fragment, assuming the models above and a connected `db`.
let ada = User::insert(&db, NewUser {
    email: "ada@example.com".to_owned(),
    age: 36,
}).await?;

let same = User::find_by_email(&db, "ada@example.com").await?;
let by_id = User::find(&db, ada.id).await?;
```

There is no identity map, no dirty tracking and no lazy-loading
proxy: a fetched struct is plain data, and every query is one you
wrote. Relations load only when you call a lazy accessor or
`include` them (see the relations guide).

## Query builder

The typed builder is the foundation; Active Record is convenience on
top. Filters are typed column expressions, parameters are always
bound, and `to_sql()` renders the Postgres-dialect SQL with
placeholders only (`to_sql_for(Dialect::Sqlite)` for SQLite) without
a database.

```rust
// Fragment, assuming the models above and a connected `db`.
let adults = User::query()
    .filter(User::AGE.ge(18))
    .order_by(User::EMAIL.asc())
    .include(User::POSTS)
    .fetch_all(&db)
    .await?;
for user in &adults {
    println!("{} has {} post(s)", user.email, user.posts().len());
}
```

Bulk insert and upsert, row locking (`FOR UPDATE`, `SKIP LOCKED` on
Postgres), offset and keyset pagination, soft-delete scopes
(`with_trashed()` / `only_trashed()`), aggregates, joins and
streaming all live on the same builder; see the aggregates/joins/
streaming guide and docs.rs for the full surface.

## Raw SQL

Raw SQL is an explicit escape hatch, never string interpolation:
every raw statement goes through `AssertSqlSafe` and parameters are
bound. A bare `&str` never executes.

```rust
// Fragment.
use relora::AssertSqlSafe;
db.raw_execute(
    AssertSqlSafe("CREATE TABLE users (id INTEGER PRIMARY KEY, \
                   email TEXT NOT NULL UNIQUE, age INTEGER NOT NULL)"),
    vec![],
).await?;
```

## Errors

All fallible operations return `relora::Result<T>` with the typed
`relora::Error` enum. Error display is sanitised: it never includes
parameter or row values. Match on variants (for example
`Error::NotFound`, `Error::Conflict` for optimistic-locking
conflicts, `Error::SerializationFailure` / `Error::Deadlock` for
retryable transaction failures) or use `Error::kind()` /
`Error::is_retryable()` instead of parsing message text.

## Complete runnable example

`crates/relora/examples/sqlite_quickstart.rs` is the full SQLite
quickstart — models, insert, typed query with batched `include` —
and runs with no server:

```sh
cargo run -p relora --features sqlite --example sqlite_quickstart
```

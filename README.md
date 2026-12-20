# Relora

An async-first Rust ORM for Postgres. Thin, SQL-shaped, and type-safe:
plain structs, a typed query builder as the foundation, and Active Record
convenience for simple CRUD. Models are defined once with
`#[derive(Model)]`.

> **Status: early development.** Migrations (`relora-migrate` +
> `relora-cli`) and Phase 2 (model derive, typed query builder
> with pagination and locking, Active Record with soft-delete and
> optimistic locking, bulk insert/upsert, Postgres driver, and
> `relora-test`) are implemented. Phase 3 is in progress:
> relation declarations (`has_many` / `has_one` / `belongs_to`),
> lazy accessor methods (`user.posts(&db).await`), and batched
> `include` eager loading (`Loaded<User, (UserPosts,)>`, with
> non-included accessors as compile errors), including nested
> includes (`include(User::POSTS.then(Post::COMMENTS))`, batched
> per level), are in; per-relation ordering/limits/filters,
> relation counts, and including soft-deleted targets are
> deferred. Do not use in production yet.

## Example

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

    // Insert (generated `NewUser`; generated/managed columns omitted):
    let ada = User::insert(&db, NewUser {
        email: "ada@example.com".to_owned(),
        age: 36,
    }).await?;

    // Typed query builder + generated unique finder:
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
            email: "grace@example.com".to_owned(),
            age: 85,
        }).await?;
        Ok(())
    }).await
}
```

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

## Design

- **Async-first, Tokio-only**, Postgres first built on
  [sqlx](https://github.com/transact-rs/sqlx); SQLite second, MySQL later.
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
- **No mock database**: `relora-test` makes real-Postgres tests painless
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
4. Phase 3 — Relations and eager loading (in progress:
   declarations, lazy accessors, `include` + nested includes in;
   per-relation ordering/limits/filters and counts deferred)
5. Phase 4 — Transactions polish, aggregates, joins, schema check
6. Phase 5 — SQLite backend

## MSRV

Rust 1.100 (latest stable policy).

## License

Dual-licensed under MIT or Apache-2.0, at your option.

Copyright (c) 2026 Ade M Ramdani

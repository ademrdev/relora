---
title: Testing with relora-test
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Testing with `relora-test`

There is deliberately no mock database. Add `relora-test` under
`[dev-dependencies]` and test against a real database with per-test
isolation.

## Postgres

Point `RELORA_TEST_DATABASE_URL` at a real Postgres whose database
name has a `test` token (a segment equal to `test`, starting with
`test_`, or ending with `_test` — `latest_production` is refused;
`DATABASE_URL` is never consulted). Each test gets an isolated
schema (the pool's whole `search_path`, no `public` fallback) with
migrations applied, factories for valid rows, rollback/truncate
isolation, and query-count assertions:

```rust
// Fragment: `migrator` is your relora::migrate::Migrator.
let test_db = relora_test::TestDb::builder()
    .setup_with_migrations(&migrator)
    .await?;
let user = User::create(&test_db, seq.next()).await?; // Factory
test_db.cleanup().await?;
```

Isolation is schema-scoped: session state is reset on every pool
acquire; truncate has no `CASCADE` and refuses
partition/inheritance trees that cross the schema boundary; cleanup
refuses when objects outside the schema depend on objects inside it
and locks every lockable relation before checking. One documented
limit: Postgres cannot lock sequences, types, or functions, so do
not run DDL referencing the test schema concurrently with cleanup
(see the `TestDb::cleanup` docs for the exact guarantee).

## SQLite

`relora_test::SqliteTestDb` needs no service: private in-memory
isolation by default, unique temp-file or guarded path modes,
DDL/migrations setup, rollback/truncate isolation, and the same
recording executor for query-count assertions.

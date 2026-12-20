# Relora

An async-first Rust ORM for Postgres. Thin, SQL-shaped, and type-safe:
plain structs, a typed query builder as the foundation, and Active Record
convenience for simple CRUD. Models are defined once with
`#[derive(Model)]`.

> **Status: early development (Phase 0 scaffold).** The API described
> below is the design target, not yet implemented. This release reserves
> the crate names and workspace structure. Do not use in production.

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

## Roadmap

1. Phase 0 — Scaffold (this release)
2. Phase 1 — Migrations (`relora-migrate` + `relora-cli`)
3. Phase 2 — Core + Postgres CRUD
4. Phase 3 — Relations and eager loading
5. Phase 4 — Transactions polish, aggregates, joins, schema check
6. Phase 5 — SQLite backend

## MSRV

Rust 1.100 (latest stable policy).

## License

Dual-licensed under MIT or Apache-2.0, at your option.

Copyright (c) 2026 Ade M Ramdani

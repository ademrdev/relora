---
title: Architecture reference: crate map and dependency rules
kind: reference
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Architecture reference: crate map and dependency rules

Read when placing code, adding a crate, or questioning a boundary.
Decisions behind this map: ADR 0001 (core boundary), ADR 0002 (sqlx /
Value / sanitised errors), ADR 0006 (facade and features).

## Crate map

| Crate | Owns | Depends on (internal) |
|---|---|---|
| `relora-core` | Model metadata, values, conditions, SQL generation, dialect abstraction, `Executor` trait, typed `Error`, `AssertSqlSafe`/`Sql` | — |
| `relora-macros` | `#[derive(Model)]`, `#[derive(TextEnum)]`, `migrations!` compile-time embedding | — |
| `relora-postgres` | Postgres pool/transaction implementing `Executor`, encode/decode, error mapping | core |
| `relora-sqlite` | SQLite pool/transaction implementing `Executor`, encode/decode, error mapping | core, macros |
| `relora-migrate` | Migration discovery, markers, checksum/locking, execution (both backends, feature-gated) | macros |
| `relora-cli` | `relora` binary: migration commands, schema-drift `check` | core, migrate, postgres?, sqlite? |
| `relora-test` | Real-database test isolation, factories, recording executor | core, macros, migrate, postgres?, sqlite? |
| `relora` | Facade: re-exports (`relora::core`), derive, guides, backend features | core, macros, migrate, postgres?, sqlite? |

`?` = optional, behind the matching backend feature.

## Dependency rules

- `relora-core` depends on neither Tokio nor sqlx, and on no other
  workspace crate. If core needs something from a driver, the boundary
  is wrong — extend `Executor`/`Value`/dialect instead.
- Drivers depend on core, never on each other. Shared backend behaviour
  belongs in core (dialect) or migrate, not copied between drivers.
- `relora-macros` stands alone (std + proc-macro tooling); generated
  code refers to `<crate>::core::...`, defaulting to `::relora`.
- `relora-test` is test support only; no runtime crate depends on it.
- The facade is the user entry point. New user-facing API is exported
  there deliberately; component crates remain usable directly.
- Backend features: `postgres` default on the facade, `sqlite`
  additive; CLI/migrate/test default to both. A SQLite-only build must
  pull no Postgres driver or TLS stack, and vice versa.
- `benches/` is outside the workspace and is evidence, not product;
  nothing in `crates/` may depend on it.

## Where things go

- New query/builder capability: core first (SQL generation + dialect),
  then driver encode/decode if a new value type is involved, then
  facade guide + tests on both backends.
- New derive attribute: macros (parse + codegen) plus core metadata if
  runtime behaviour changes.
- Migration behaviour: `relora-migrate`; CLI surface in `relora-cli`
  stays thin over it.
- Test-isolation behaviour: `relora-test`; never a mock database
  (ADR 0005).

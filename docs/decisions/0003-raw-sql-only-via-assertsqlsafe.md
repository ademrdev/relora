---
title: 0003. Raw SQL only via explicit AssertSqlSafe, parameters always bound
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0003. Raw SQL only via explicit AssertSqlSafe, parameters always bound

Recorded retrospectively on 2026-12-31; the decision predates this
record and is embodied in the code.

## Context

Every ORM needs an escape hatch for SQL the builder cannot express. The
usual escape hatch — executing a bare string — is also the usual
injection and audit hole.

## Decision

Raw SQL executes only through `raw_*` methods gated by
`relora_core::AssertSqlSafe`, or by converting to `Sql` for the
`Executor` trait. A bare `&str` never executes. Parameters are always
bound, never interpolated. `Sql` carries provenance (generated vs
asserted); rollback-mode test transactions reject asserted raw SQL
outright, so `COMMIT` cannot break rollback isolation.

## Considered options

- `execute(&str)` convenience API: rejected; unauditable and unsafe by
  default.
- No raw SQL at all: rejected; real schemas need it, and users would
  bypass Relora entirely instead.

## Consequences

Every raw-SQL call site is greppable and reviewable. The cost is one
explicit assertion type at each call site, which is the point.

## Confirmation

`Executor` methods take `Sql`, obtainable only from generated SQL or an
`AssertSqlSafe` conversion (driver crate docs); README "Notes" records
the provenance rule.

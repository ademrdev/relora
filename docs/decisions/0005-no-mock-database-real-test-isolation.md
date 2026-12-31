---
title: 0005. No mock database; relora-test gives isolated real databases
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0005. No mock database; relora-test gives isolated real databases

Recorded retrospectively on 2026-12-31; the decision predates this
record and is embodied in the code.

## Context

Mock databases test the mock. SQL dialect differences, constraint
behaviour, transaction semantics and migration correctness only exist in
a real database — but real-database tests are usually painful enough
that people skip them.

## Decision

Relora deliberately provides no mock database. `relora-test` makes
real-database tests the easy path: per-test isolated Postgres schema
(or guarded temporary SQLite file), migrations or DDL applied on setup,
rollback/truncate isolation, factories for valid rows, and a recording
executor for query-count assertions. Test database URLs must name a
test database (a `test` segment in the name); production-looking names
are refused, and `DATABASE_URL` is never consulted.

## Considered options

- Mock/fake executor for unit tests: rejected as a shipped product;
  it would encode guesses about SQL behaviour.
- Shared test database without isolation: rejected; order-dependent,
  flaky tests follow.

## Consequences

Tests prove behaviour against the real engines, including in Relora's
own CI. The cost is needing a Postgres for the full suite; SQLite tests
need no service, and Postgres tests skip locally without
`RELORA_TEST_DATABASE_URL` (CI always provides it).

## Confirmation

`relora-test` crate docs; README "Testing"; CI runs real-Postgres and
SQLite integration targets explicitly so coverage cannot silently drop.

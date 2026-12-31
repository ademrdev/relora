---
title: 0001. Core is runtime- and sqlx-agnostic; backends implement Executor
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0001. Core is runtime- and sqlx-agnostic; backends implement Executor

Recorded retrospectively on 2026-12-31; the decision predates this
record and is embodied in the code.

## Context

An ORM core — model metadata, query building, SQL generation — does not
need a runtime or a driver. Coupling it to one makes the other backend a
second-class citizen and forces every consumer to inherit the coupling.

## Decision

`relora-core` depends on neither Tokio nor sqlx. It owns model metadata,
values, conditions, SQL generation, the dialect abstraction, the
`Executor` trait boundary and the typed error. Backend crates
(`relora-postgres`, `relora-sqlite`) depend on core and implement
`Executor` for their pool and transaction types; drivers never depend on
each other. Backend SQL differences are named in core's dialect module so
generated SQL is parameterised by dialect instead of assuming Postgres.

## Considered options

- Single crate with backend features: rejected; feature unification and
  driver types leak into core, and SQLite-only builds pull Postgres code.
- Core built directly on sqlx: rejected; the query builder and metadata
  would inherit sqlx's types and release cadence.

## Consequences

Query code is identical inside and outside transactions and across
backends. The cost is a `Value` boundary and per-backend encode/decode
work (ADR 0002), and new backends must implement `Executor` in full.

## Confirmation

`crates/relora-core/Cargo.toml` lists no tokio/sqlx dependency; crate
`//!` docs state the boundary. A dependency-allowlist check is planned
(spec 0001, PR 2) to enforce this in CI rather than by review alone.

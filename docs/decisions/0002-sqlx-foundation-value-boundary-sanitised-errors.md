---
title: 0002. sqlx driver foundation, Value boundary, sanitised typed errors
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0002. sqlx driver foundation, Value boundary, sanitised typed errors

Recorded retrospectively on 2026-12-31; the decision predates this
record and is embodied in the code.

## Context

Relora needs async Postgres and SQLite drivers with pooling, prepared
statements and TLS. Writing wire protocols is not the product. At the
same time, database errors and logs must never leak parameter or row
values — an ORM that prints user data into error messages is a liability.

## Decision

Drivers are built on sqlx. Values cross the core/driver boundary as
`relora_core::Value`; drivers encode/decode and map sqlx errors into the
typed `relora_core::Error` (thiserror), carrying constraint metadata and
SQLSTATE / SQLite extended result codes only — never data values. Error
`Display` must never include parameter or row values. Tracing on
execution paths uses `skip_all` with explicit safe fields; values,
secrets and connection strings are never logged.

## Considered options

- Hand-rolled drivers: rejected; enormous surface, no user benefit.
- Exposing sqlx types in the public API: rejected; it would weld core
  and user code to sqlx (see ADR 0001).
- Passing driver errors through unwrapped: rejected; they can embed
  values and differ per backend, breaking the typed-error contract.

## Consequences

One error vocabulary across backends; safe logs by construction. The
cost is encode/decode code per backend and occasional loss of driver
detail, accepted deliberately.

## Confirmation

Driver crate `//!` docs state the mapping; `CONTRIBUTING.md` code
standards forbid value leakage; tests cover error mapping.

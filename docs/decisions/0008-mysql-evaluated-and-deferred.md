---
title: 0008. MySQL evaluated and deliberately deferred
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0008. MySQL evaluated and deliberately deferred

Recorded retrospectively on 2026-12-31; the evaluation predates this
record and was previously summarised in the README.

## Context

MySQL is the obvious third backend to ask for. Adding a backend is not
a driver file; it is a dialect, a migration story, and a permanent test
matrix commitment. The evaluation asked whether Relora's core promises
survive MySQL's semantics.

## Decision

MySQL is not implemented. The evaluation found: no `RETURNING`, so
Active Record and bulk/upsert would need a write-then-read redesign;
upsert conflict targeting is not column-specific; no partial unique
indexes for soft-delete uniqueness; and DDL implicitly commits, so
migrations cannot be transactional (breaking ADR 0004's guarantee).
Each item erodes a core promise rather than merely adding work, so the
backend is deferred until either MySQL semantics change or a design
preserves the promises — at which point this ADR is superseded, not
edited.

## Considered options

- Implement MySQL with documented weaker guarantees: rejected; two
  tiers of correctness under one API misleads users.
- Implement MySQL first, fix semantics later: rejected; YAGNI, and the
  redesign cost lands on existing Postgres/SQLite users.

## Consequences

Users who need MySQL today should choose Diesel or SeaORM; the README
comparison table says so plainly. Relora's guarantees stay uniform
across the backends it does ship.

## Confirmation

No MySQL crate, feature or dialect exists; README "Deferred" and the
comparison table state the position.

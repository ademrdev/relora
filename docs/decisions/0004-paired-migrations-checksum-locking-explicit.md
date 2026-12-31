---
title: 0004. Paired up/down migrations, checksum and locking, explicit execution
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0004. Paired up/down migrations, checksum and locking, explicit execution

Recorded retrospectively on 2026-12-31; the decision predates this
record and is embodied in the code.

## Context

Schema change is where ORMs do the most damage: auto-sync and
model-diff generation guess at intent, and unguarded runners race each
other in production.

## Decision

Migrations are SQL files the developer writes, in timestamp-versioned
pairs `<version>_<name>.up.sql` / `<version>_<name>.down.sql`. The down
file is required, or must carry an explicit
`-- relora:irreversible <reason>` marker; either file may opt out of
transactional execution with `-- relora:no-transaction` (e.g.
`CREATE INDEX CONCURRENTLY`). Applied migrations are checksum-validated,
execution is lock-guarded (advisory lock on Postgres) and transactional
where the backend allows, and running migrations is always explicit —
library or `relora migrate` CLI — never automatic on application
startup. No model-diff generation, no schema sync.

## Considered options

- Forward-only migrations: rejected for Relora itself; paired downs make
  local development and test teardown reversible, with irreversibility
  stated explicitly rather than discovered. (Applications may still
  treat production as forward-only by policy.)
- Generated migrations from model diffs: rejected; SQL the developer
  wrote is the source of truth.
- Auto-migrate on startup: rejected; deploys must control when schema
  changes.

## Consequences

Migration history is reviewable SQL with tamper evidence. The cost is
writing the down file, or consciously marking irreversibility.

## Confirmation

`relora-migrate` crate docs describe pairing, markers, checksums and
locking; migration tests run against real Postgres and SQLite in CI.

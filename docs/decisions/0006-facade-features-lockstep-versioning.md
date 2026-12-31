---
title: 0006. Facade crate with backend features; lockstep versioning
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0006. Facade crate with backend features; lockstep versioning

Recorded retrospectively on 2026-12-31; the decision predates this
record and is embodied in the code.

## Context

Eight crates is the right internal structure (ADR 0001) and the wrong
first-run experience. Users should add one dependency; maintainers
should not version eight crates independently while the API is young.

## Decision

The `relora` facade crate is the entry point: it re-exports core as
`relora::core`, provides the derive macros and guides, and gates
backends behind features — `postgres` by default, `sqlite` additive, so
`--no-default-features --features sqlite` builds SQLite-only with no
Postgres driver. `relora-cli`, `relora-migrate` and `relora-test` follow
the same feature pattern. All crates share one workspace version and
publish together; per-crate releases are not offered. Versioning is
semver with the pre-1.0 caveat: breaking changes may land in minor
releases and are called out in the changelog.

## Considered options

- Users depend on component crates directly: rejected as the default
  path; still possible for core-only use via `#[relora(crate = "...")]`.
- Independent per-crate versioning: rejected pre-1.0; compatibility
  matrix cost with no user benefit yet.

## Consequences

One dependency, one version number, feature-selected backends. The cost
is releasing all crates together even when one changed.

## Confirmation

Feature definitions in `crates/relora/Cargo.toml` and siblings;
`CONTRIBUTING.md` releases section; workspace version in root
`Cargo.toml`.

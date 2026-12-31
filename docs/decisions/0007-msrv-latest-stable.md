---
title: 0007. MSRV policy is latest stable
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0007. MSRV policy is latest stable

Recorded retrospectively on 2026-12-31; the decision predates this
record and is stated in `CONTRIBUTING.md`.

## Context

A conservative MSRV widens the potential user base and taxes every
change: no new language features, dependency versions capped by old
compilers, CI matrix growth. Relora is pre-1.0 with no production track
record; its early adopters can run current Rust.

## Decision

MSRV is the latest stable Rust. The workspace declares it
(`rust-version` in root `Cargo.toml`, currently 1.100) and
`rust-toolchain.toml` pins the exact toolchain (currently 1.100.1) so
local and CI builds match. Raising the MSRV with a new stable release
is routine maintenance, not a breaking-change event pre-1.0, and is
noted in the changelog when it happens.

## Considered options

- Conservative MSRV (e.g. stable minus several releases): rejected for
  now; revisit at 1.0 when the user base justifies the tax.
- Nightly features: rejected; latest stable is the ceiling as well as
  the floor.

## Consequences

New language and std features are available immediately; some users on
old toolchains cannot adopt Relora yet. That trade is explicit in the
README MSRV badge and section.

## Confirmation

`rust-version` and `rust-toolchain.toml` agree; CI builds with the
pinned toolchain; README states the policy.

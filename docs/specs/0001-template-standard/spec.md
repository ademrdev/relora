---
title: Spec 0001: Bring Relora up to the template documentation/organisation standard
kind: spec
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Spec 0001: Bring Relora up to the template documentation/organisation standard

## Problem

Relora's code organisation is strong — clean crate boundaries, enforced
documentation, panic-freedom, real-database tests — but its repository
organisation lags the standard set by the rust-sveltekit-starter
template: no agent rulebook or decision records, fifteen production
files over the 500-line rule, dependency versions declared per crate,
eight identical crate READMEs, a root README composed like a spec/plan
rather than for humans, no `llms.txt` for AI assistants using the ORM,
CI strong but unhardened and not mirrored by one local command, no
property-based tests, and benchmark code outside the workspace never
built in CI. Knowledge lives in chat history and phase prose instead of
the repository.

## Goals

- A fresh agent or contributor can state the boundaries, rules, exact
  commands and current state from the repository alone.
- Three documentation audiences served separately: humans (README),
  contributors/agents changing Relora (`AGENTS.md` + `docs/`), AI
  assistants using Relora (`llms.txt`/`llms-full.txt`).
- The eight code-quality rules enforced by CI where they are checkable,
  not left as prose.
- Zero production files over 500 lines; dependency versions defined once.

## Non-goals

- No public API changes, feature work or ORM redesign.
- No version bump or release as part of this programme.
- No weakening of any existing check to make a step pass.

## Acceptance criteria

- WHEN a fresh agent reads `AGENTS.md` + `docs/README.md` +
  `docs/state/current.md` THE SYSTEM SHALL let it explain the
  architecture, run the gates, and state the next step without chat
  history.
- WHEN a production source file exceeds 500 lines THE SYSTEM SHALL fail
  CI.
- WHEN a dependency version changes THE SYSTEM SHALL require editing
  only root `Cargo.toml`.
- WHEN a human opens the root README THE SYSTEM SHALL let them decide
  and run a quickstart without reading spec/plan material.
- WHEN an AI assistant is given `llms.txt` THE SYSTEM SHALL let it
  write compiling Relora code (models, relation include, migration).
- WHEN benchmarks break THE SYSTEM SHALL surface it in CI, or the
  benchmark code SHALL no longer exist as unverified evidence.

## Open questions

- `cargo nextest` adoption depends on explicit `--test` target
  invocations surviving; decide in PR 2 with evidence.
- Benchmarks: CI-check weekly vs archive as research (PR 8, maintainer
  call; recommendation is CI-check while pre-1.0).

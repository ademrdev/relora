---
title: Current state
kind: state
status: current
created: 2026-12-31
updated: 2026-12-31
---

# Current state

Handoff note, rewritten at each handoff (≤100 lines). History lives in
git; decisions live in `docs/decisions/`; read `docs/README.md` first.

## Done

- Relora 0.1.1 released (2026-12-21): async Rust ORM for Postgres and
  SQLite — model derive, typed query builder, Active Record, relations
  with batched `include`, transactions with retry/timeout, aggregates,
  joins, streaming, schema-drift check, paired migrations with CLI,
  `relora-test` real-database isolation. Eight crates, lockstep
  versioning (ADR 0006), MSRV latest stable (ADR 0007).
- MySQL evaluated and deliberately deferred (ADR 0008).
- Dependabot PRs #4–#6 merged 2026-12-31 (thiserror, tokio, uuid
  lockfile bumps).
- Spec 0001 (template-standard programme, audited 2026-12-31)
  complete: PRs 1–8 merged 2026-12-31 as #7–#14 (`a8fb0d6`
  AGENTS.md/docs/ADRs; `fae91e9` justfile + CI hardening, new
  jobs required in branch protection; `0ff30ce`
  `[workspace.dependencies]`, empty lockfile diff; `ae73d81`
  human README + `llms.txt`/`llms-full.txt` + slim crate
  READMEs; `81c07a1` split cursor/markers; `b5483fc` split
  remaining oversized files + CI-enforced 500-line limit;
  `d004ae9` property tests, no bugs found; `7b2a3c2` weekly
  benchmark compile-check). Detail in spec 0001 tasks.
- Follow-up docs PR #15 (`5c02375`, Ade's decisions): README
  quickstart DDL framed as demo-only; `llms.txt` links pinned
  to the release tag, enforced by `check-docs`.
- **Relora 0.1.2 released 2026-12-31** (housekeeping: docs, CI,
  refactors, tests; no API/behaviour change). Ade reviewed the
  programme and approved tag + publish. Prepared in #16
  (`aae7e9a`); publishing automated in #17 (`f7c5e82`):
  `release.yml` publishes all eight crates via crates.io Trusted
  Publishing (OIDC, `release` environment) on `v*` tags,
  idempotently — no long-lived registry token anywhere. Tag
  `v0.1.2` on `f7c5e82`; workflow run 52964316777 succeeded;
  all eight crates verified at 0.1.2 on crates.io and the
  tag's `llms.txt` links resolve.

## In progress

- Nothing. docs.rs build for 0.1.2 was still pending at
  publish time; verify it landed.

## Next

- Ade's call on next functional work. Deferred, recorded:
  nextest adoption PR; property-coverage notes (3-column
  cursor ordering, fuller pragma lists).

## Known gaps / traps

- The 500-line rule is enforced by `check-architecture`
  (production files under `crates/*/src/**`; `tests.rs`/`tests/`
  and `@generated`-marked files excluded). Largest production
  file is 494 lines; purely-test files over 500 remain
  (`database/tests.rs` 793, `schema/tests.rs` 533,
  `relation_load/tests.rs` 519) and are excluded by design.
- `llms-full.txt` is generated: edit guides/`llms.txt`, then
  `just gen-llms`; never hand-edit the generated file.
  `llms.txt` links pin `v<workspace-version>` (never `main`);
  bump pins with the version at release. Tags before v0.1.2
  predate `llms.txt`; from v0.1.2 each tag carries its own.
- `benches/` (~10,500 lines) sits outside the workspace; it is
  compile-checked weekly/on demand (`just check-benches`), never
  run in CI, and its numbers are dated 2026-12-21 evidence (see
  BENCHMARKS.md). Machete covers it; deny/audit do not, by design
  (competitor pins, not product dependencies).
- Postgres tests skip silently without `RELORA_TEST_DATABASE_URL`
  locally; CI always provides it. A local green run without it proves
  less — say so when reporting.
- Branch protection is strict: PRs must be up to date with `main` and
  pass `fmt / clippy / test / doc`, `audit / machete / typos` and
  `docs / architecture`. Merge one at a time, rebase the next; never
  admin-bypass.

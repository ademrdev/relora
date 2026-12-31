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
- Spec 0001 PR 1 merged 2026-12-31 as #7 (`a8fb0d6`): `AGENTS.md`,
  `docs/` with seeded ADRs 0001–0009, de-phased user-facing language.
- Spec 0001 PR 2 merged 2026-12-31 as #8 (`fae91e9`): `justfile`
  mirroring CI (`just check`), SHA-pinned actions, read-only
  permissions, PR concurrency cancellation, audit/machete/typos and
  `check-docs`/`check-architecture` gates — the two new jobs are also
  required checks in branch protection.
- Audit against the rust-sveltekit-starter template standard
  (2026-12-31): boundaries, documentation enforcement, panic-freedom
  and tests already meet the standard; organisation does not. The
  remediation programme is spec 0001.

## In progress

- Spec 0001 PR 3: `[workspace.dependencies]` single source of truth
  for dependency versions; member manifests inherit. Open for review
  at time of writing; not merged.

## Next (spec 0001, in order)

4. Human README rewrite + `llms.txt`/`llms-full.txt` + slim crate
   READMEs (today eight identical 727-line copies).
5. Split `cursor.rs` (1,056) and `markers.rs` (1,039).
6. Split the remaining thirteen production files over 500 lines, then
   enforce the limit in CI.
7. Property-based tests (cursor, value, schema diff, markers).
8. Benchmarks compile-checked in CI weekly, or archived as research.

## Known gaps / traps

- Fifteen production files exceed the 500-line rule (largest above);
  do not add new ones.
- Root README is still spec/plan-shaped below the quickstarts until
  PR 4; spec material belongs in `docs/` meanwhile.
- No `llms.txt` yet (PR 4): AI assistants using Relora fall back to
  README + docs.rs.
- `benches/` (~10,500 lines) sits outside the workspace and is not
  built in CI; treat its numbers as dated evidence (see BENCHMARKS.md).
- Postgres tests skip silently without `RELORA_TEST_DATABASE_URL`
  locally; CI always provides it. A local green run without it proves
  less — say so when reporting.
- Branch protection is strict: PRs must be up to date with `main` and
  pass `fmt / clippy / test / doc`, `audit / machete / typos` and
  `docs / architecture`. Merge one at a time, rebase the next; never
  admin-bypass.

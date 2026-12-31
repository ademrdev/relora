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
- Spec 0001 PR 3 merged 2026-12-31 as #9 (`0ff30ce`):
  `[workspace.dependencies]` single source of truth, empty
  `Cargo.lock` diff.
- Spec 0001 PR 4 merged 2026-12-31 as #10 (`ae73d81`): human
  README rewrite + `llms.txt`/`llms-full.txt` (generated from
  `docs/guides/`, drift-checked) + slim crate READMEs.
- Spec 0001 PR 5 merged 2026-12-31 as #11 (`81c07a1`): split
  `cursor.rs` (1,056) and `markers.rs` (1,039) into module
  directories under the 500-line limit, pure move.
- Spec 0001 PR 6 merged 2026-12-31 as #12 (`b5483fc`): split
  the remaining thirteen production files over 500 lines (pure
  moves, paths preserved via re-exports) and enforce the limit
  mechanically in `check-architecture`. The oversized list is
  empty and the limit is a CI gate, not a convention.
- Spec 0001 PR 7 merged 2026-12-31 as #13 (`d004ae9`):
  property-based tests (cursor, value, schema diff, markers)
  with `proptest` 1.12 as a dev-only dependency of
  `relora-core` and `relora-migrate`. No production changes.
- Spec 0001 PR 8 merged 2026-12-31 as #14 (`7b2a3c2`):
  benchmarks kept and compile-checked in CI weekly + on demand
  (`.github/workflows/benchmarks.yml`, `just check-benches`),
  not archived. **Spec 0001 programme complete: PRs 1–8 all
  merged.**
- Follow-up docs PR (2026-12-31, Ade's decisions): README
  quickstart DDL framed as demo-only; `llms.txt` links pinned
  to the release tag, enforced by `check-docs`.

## In progress

- Release 0.1.2 prepared (2026-12-31): Ade reviewed the programme,
  approved the release; changelog cut, `llms.txt` pins at `v0.1.2`.
- Publishing automated (2026-12-31): Ade approved tag + publish;
  no local crates.io token, so `release.yml` publishes via
  Trusted Publishing (OIDC) on `v*` tags, idempotently. Trusted
  publisher must be configured per crate before tagging.

## Next

- Once configured: tag `v0.1.2`, watch publish, verify docs.rs.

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

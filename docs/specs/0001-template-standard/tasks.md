---
title: Tasks 0001: Template-standard organisation pass
kind: spec
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Tasks 0001: Template-standard organisation pass

Checklist for spec 0001. Update in the same change that completes a
task; rewrite `docs/state/current.md` at each handoff.

- [x] PR 1 — `AGENTS.md` + `docs/` skeleton + seeded ADRs 0001–0009 +
      de-phased user-facing language (merged as #7, `a8fb0d6`)
- [x] PR 2 — `justfile` mirroring CI + CI hardening (SHA-pinned
      actions, read-only permissions, concurrency cancellation,
      audit/machete/typos, `check-docs`, `check-architecture`;
      merged as #8, `fae91e9`; new jobs added to required checks)
- [x] PR 3 — `[workspace.dependencies]` single source of truth;
      lockfile unchanged (merged as #9, `0ff30ce`)
- [x] PR 4 — Human README rewrite + `llms.txt`/`llms-full.txt`
      (generated, drift-checked, compile-tested snippets) + slim
      crate READMEs (merged as #10, `ae73d81`)
- [x] PR 5 — Split `cursor.rs` (1,056) and `markers.rs` (1,039)
      (merged as #11, `81c07a1`)
- [x] PR 6 — Split remaining thirteen files over 500 lines; enforce
      the limit in CI (merged as #12, `b5483fc`)
- [x] PR 7 — Property-based tests (cursor, value, schema diff,
      markers) (merged as #13, `d004ae9`)
- [x] PR 8 — Benchmarks CI-checked weekly, or archived as research
      (merged as #14, `7b2a3c2`; decision: keep and compile-check
      weekly + on demand, not archive)
- [x] Follow-up docs PR — README quickstart demo-DDL framing +
      `llms.txt` version-pinned links with version-matching
      instruction and `check-docs` gate (Ade's decisions,
      2026-12-31). Programme complete; next is Ade's review and
      the release decision.

## Decisions pending

- [x] `cargo nextest` adoption — evaluated in PR 2, deferred.
      Evidence: explicit `--test` targets run unchanged
      (`cargo nextest run -p relora-sqlite --test parity`, 10/10) and
      the macro probe works via `--run-ignored only`; but nextest
      does not run doctests (36 currently pass under `cargo test
      --doc`, would need a separate step) and its process-per-test
      model changes the Postgres connection/parallelism profile,
      unproven against real Postgres. Revisit as its own PR with a
      CI comparison, not inside a hardening PR.
- [x] `proptest` dev-dependency approval (PR 7) — approved;
      1.12, `std`-only features, dev-dependency of `relora-core`
      and `relora-migrate` only
- [x] Benchmarks keep-and-check vs archive (PR 8) — decided:
      keep, compile-checked weekly + on demand while pre-1.0 so
      they cannot rot silently; results stay dated evidence

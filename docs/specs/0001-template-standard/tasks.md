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

- [ ] PR 1 — `AGENTS.md` + `docs/` skeleton + seeded ADRs 0001–0009 +
      de-phased user-facing language (in progress, branch
      `docs/agents-and-docs`)
- [ ] PR 2 — `justfile` mirroring CI + CI hardening (SHA-pinned
      actions, read-only permissions, concurrency cancellation,
      audit/machete/typos, `check-docs`, `check-architecture`)
- [ ] PR 3 — `[workspace.dependencies]` single source of truth;
      lockfile unchanged
- [ ] PR 4 — Human README rewrite + `llms.txt`/`llms-full.txt`
      (generated, drift-checked, compile-tested snippets) + slim
      crate READMEs
- [ ] PR 5 — Split `cursor.rs` (1,056) and `markers.rs` (1,039)
- [ ] PR 6 — Split remaining thirteen files over 500 lines; enforce
      the limit in CI
- [ ] PR 7 — Property-based tests (cursor, value, schema diff,
      markers)
- [ ] PR 8 — Benchmarks CI-checked weekly, or archived as research

## Decisions pending

- [ ] `cargo nextest` adoption (PR 2; only if explicit `--test`
      invocations survive)
- [ ] `proptest` dev-dependency approval (PR 7)
- [ ] Benchmarks keep-and-check vs archive (PR 8)

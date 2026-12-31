---
title: Plan 0001: Template-standard organisation pass
kind: spec
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Plan 0001: Template-standard organisation pass

Eight small, independently mergeable, behaviour-preserving PRs, in
order. Documentation first so later PRs execute under the new rules;
mechanical manifest work before file splits; enforcement as a ratchet
at the end of each area, never big-bang. Strict branch protection:
merge one at a time, rebase the next onto the new `main`, fresh
required-check run each time, never admin-bypass.

1. **`AGENTS.md` + `docs/` + seeded ADRs** — rulebook, vendor shims,
   docs kinds with index/state/templates, ADRs 0001–0009 recording
   existing decisions, architecture reference, development guide,
   release runbook, de-phased user-facing language. No code changes.
2. **`justfile` + CI hardening** — `just check` mirroring CI,
   `check-docs` (frontmatter, links, index, line budgets),
   `check-architecture` (dependency allowlist, banned patterns),
   SHA-pinned actions, read-only permissions, concurrency cancellation,
   cargo-audit/machete/typos gates. Required check name
   `fmt / clippy / test / doc` stays unchanged.
3. **`[workspace.dependencies]`** — every version defined once in root
   `Cargo.toml`; features stay per-crate. Lockfile must not change.
4. **Human README + `llms.txt`** — README rewritten human-first
   (~200–300 lines, depth linked into `docs/`); `llms.txt` index and
   generated, drift-checked `llms-full.txt` with compile-tested
   snippets; eight identical crate READMEs slimmed to crate-specific
   pages.
5. **Split the thousand-line files** — `relora-core/src/cursor.rs`
   (1,056) and `relora-migrate/src/markers.rs` (1,039) along existing
   seams; move-only diffs, test count unchanged.
6. **Split the remaining thirteen** production files over 500 lines
   (largest `relora-migrate/src/sqlite/db.rs`, 842), one crate per
   commit, then enforce the limit in `check-architecture`/CI.
7. **Property-based tests** where invariants matter: cursor round-trip
   and tamper rejection, `Value` conversions, schema-diff convergence,
   migration-marker parsing. New dev-dependency (`proptest`
   recommended) needs explicit maintainer approval.
8. **Benchmarks** — weekly CI compile-check of `benches/`, or archive
   as research and delete the code. Maintainer call.

## Risks

Low throughout. The only behaviour-adjacent work is file splits
(PRs 5–6), mitigated by unchanged test counts and move-only diffs. The
only new dependencies are dev/tooling, each approved explicitly.
Elapsed time is dominated by CI and review cycles under strict branch
protection, not by typing.

## Verification per PR

The exact gates in `docs/guides/development.md` (from PR 2, `just
check`), Postgres integration tests with `RELORA_TEST_DATABASE_URL`
set, feature-combination builds, rustdoc `-D warnings`, cargo-deny.
Report commands actually run; a skipped Postgres test is not a pass.

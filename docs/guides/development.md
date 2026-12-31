---
title: Development setup and gates
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Development setup and gates

How to build, test and verify Relora locally. `CONTRIBUTING.md` is the
human entry point and links here; `AGENTS.md` carries the short rules.

## Prerequisites

- Rust 1.100.1, pinned in `rust-toolchain.toml`; rustup installs it
  automatically. MSRV policy is latest stable (ADR 0007).
- `just` 1.51.0 plus the gate tools, at the exact versions CI pins:
  `cargo install just --version 1.51.0 --locked`, then
  `just install-tools` (cargo-audit, cargo-deny, cargo-machete,
  typos-cli). Python 3 for the two check scripts (stdlib only).
- For Postgres tests: a real Postgres you may create/drop schemas in.
- SQLite tests need no service.

## Test databases

Point `RELORA_TEST_DATABASE_URL` at a database whose name has a `test`
segment (`test`, `test_*`, or `*_test`; e.g. `relora_test`). Tests that
need it skip silently without it locally; CI always provides it. A
local green run without the variable therefore proves less — say so
when reporting results. `DATABASE_URL` is never consulted by tests.

## Gates

`just check` is the full gate and mirrors CI exactly — every CI job
runs one of these recipes, so local and CI cannot drift. The one
exception is `just check-benches`, the compile-only bench check,
which runs weekly/on demand rather than on every PR and is not part
of `just check` (see the CI jobs paragraph below). The underlying
commands, for when you need one gate in isolation:

```sh
just check              # everything below, in one run
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
just test-postgres      # explicit Postgres targets; URL env required
just test-sqlite        # explicit SQLite targets + SQLite-only facade
cargo test --workspace --no-default-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
cargo deny --all-features check
cargo audit
cargo machete crates benches
typos
python3 scripts/check-docs.py
python3 scripts/check-architecture.py
cargo test -p relora-migrate --test macro_compile -- --ignored
just check-benches      # compile-check benches/ (weekly CI; not in just check)
```

Notes on the less obvious gates:

- `just check` runs the Postgres integration targets when
  `RELORA_TEST_DATABASE_URL` is set and skips them loudly when it is
  not. CI always sets it.
- Explicit `--test` target lists exist so coverage cannot silently
  disappear if a target is renamed; the recipe fails instead.
- `cargo audit` complements cargo-deny's advisories check: same
  RustSec database, but audit also surfaces unmaintained/unsound
  crates and yanked versions with different defaults. Both are cheap;
  keep both.
- `cargo machete` covers `crates/` and `benches/` (`cargo machete
  crates benches`), with one documented ignore: `libsqlite3-sys` in
  the two Diesel bench manifests is feature-only (it enables
  `bundled`), so no code names it and machete cannot see the use.
  `cargo-deny` and `cargo-audit` stay scoped to the shipped
  workspace (`crates/` and the root `Cargo.lock`): the benches pin
  competitor libraries as comparison evidence, not product
  dependencies, so their licences/advisories are not Relora's
  shipping policy (see BENCHMARKS.md).
- Dependency versions live once in root `[workspace.dependencies]`;
  member manifests inherit (`workspace = true`) and add only features
  or `optional`. Bump a version there, never in a member manifest.
- `check-architecture` holds an exact dependency allowlist (workspace
  and external, normal/dev/build) plus exact backend feature wiring.
  Any new dependency edge fails until added there deliberately — that
  is the ask-first rule made mechanical.
- `check-docs` enforces frontmatter, index completeness, link
  resolution, vendor-shim sync and the AGENTS/state line budgets.
- `cargo nextest` was evaluated in spec 0001 PR 2 and deferred:
  explicit `--test` targets and `--run-ignored` survive, but nextest
  does not run doctests and its process-per-test Postgres profile is
  unproven. See `docs/specs/0001-template-standard/tasks.md`.

CI jobs: `fmt / clippy / test / doc` (the required branch-protection
check; name deliberately unchanged), macro compile probe, cargo-deny,
`audit / machete / typos`, `docs / architecture`, and CodeQL.
Separately, `benchmarks.yml` compile-checks `benches/` weekly
(Wednesday 05:23 UTC) and on `workflow_dispatch` via
`just check-benches` — compile-only, it never runs the benchmarks,
and it is not a required check; a red run means fix or retire the
benches, not block the product. Actions are pinned by commit SHA
with version comments, permissions are read-only except CodeQL's
scoped `security-events: write`, and superseded pull-request runs
cancel while main/scheduled runs never do. PRs must be up to date
with `main`.

## Verify

All gates exit 0, and — with `RELORA_TEST_DATABASE_URL` set — the
Postgres integration tests report as run, not skipped.

## Troubleshooting

- Postgres tests all "pass" instantly: the URL variable is unset and
  they skipped. Set it and re-run.
- Test database refused: the database name has no `test` segment.
  Rename the database; do not work around the guard.
- Clippy fails on `unwrap`/`expect`/`panic` in new code: that is rule 7
  working. Return a typed error instead; tests are exempt.
- `check-architecture` rejects a dependency you just added: that is
  the ask-first rule working. Get the dependency approved, then add
  the edge to `scripts/check-architecture.py` in the same PR.
- `check-docs` rejects a new doc: it needs frontmatter and an index
  line in `docs/README.md`, in the same change.

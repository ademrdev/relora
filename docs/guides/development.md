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
- For Postgres tests: a real Postgres you may create/drop schemas in.
- SQLite tests need no service.

## Test databases

Point `RELORA_TEST_DATABASE_URL` at a database whose name has a `test`
segment (`test`, `test_*`, or `*_test`; e.g. `relora_test`). Tests that
need it skip silently without it locally; CI always provides it. A
local green run without the variable therefore proves less — say so
when reporting results. `DATABASE_URL` is never consulted by tests.

## Gates (exact commands, from repository root)

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace --all-features
cargo test --workspace --no-default-features
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps
cargo deny check
```

CI additionally runs explicit Postgres and SQLite integration test
targets (so coverage cannot silently disappear if a target is renamed),
a macro compile probe, and CodeQL. The required branch-protection
check is `fmt / clippy / test / doc`; PRs must also be up to date with
`main`. A `justfile` mirroring CI is planned (spec 0001, PR 2); until
then this list is canonical.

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

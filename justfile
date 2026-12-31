# Task runner recipes mirroring CI (.github/workflows/ci.yml) exactly:
# every CI gate is one of these recipes, so local and CI cannot drift.
# Run `just` (or `just --list`) to see everything; `just check` is the
# full gate. See docs/guides/development.md for prerequisites.
#
# One-time local tooling (versions match the pins CI installs):
#   cargo install just --version 1.51.0 --locked
#   cargo install cargo-audit --version 0.23.0 --locked
#   cargo install cargo-deny --version 0.22.3 --locked
#   cargo install cargo-machete --version 0.10.1 --locked
#   cargo install typos-cli --version 1.53.0 --locked
# (`just install-tools` runs exactly those, minus just itself.)

# List available recipes.
default:
    @just --list

# Full gate, mirroring CI (Postgres tests need RELORA_TEST_DATABASE_URL).
check: fmt clippy test test-sqlite test-no-default doc deny audit machete typos check-docs check-llms check-architecture macro-probe
    #!/usr/bin/env bash
    set -euo pipefail
    if [ -n "${RELORA_TEST_DATABASE_URL:-}" ]; then
        just test-postgres
    else
        echo "just check: RELORA_TEST_DATABASE_URL unset — Postgres integration tests SKIPPED (CI runs them)"
    fi

# Format check.
fmt:
    cargo fmt --all --check

# Clippy pedantic, warnings as errors, all targets and features.
clippy:
    cargo clippy --workspace --all-targets --all-features -- -D warnings

# Test suite, all features (Postgres tests skip without the URL env).
test:
    cargo test --workspace --all-features

# Postgres integration tests, explicit targets; URL env required.
test-postgres:
    #!/usr/bin/env bash
    set -euo pipefail
    test -n "${RELORA_TEST_DATABASE_URL:-}"
    cargo test -p relora -p relora-postgres -p relora-migrate -p relora-test -p relora-cli --all-features
    cargo test -p relora --all-features --test postgres_include --test postgres_aggregates --test postgres_joins --test postgres_streaming
    cargo test -p relora-postgres --all-features --test transaction_polish --test transaction_timeout_cancel --test schema_check
    cargo test -p relora-cli --all-features --test check_cli

# SQLite tests, explicit targets, plus SQLite-only facade.
test-sqlite:
    cargo test -p relora-sqlite --test parity --test parity_relations --test lock_contention
    cargo test -p relora-migrate --test sqlite --test sqlite_lock
    cargo test -p relora-cli --test sqlite_cli
    cargo test -p relora-test --lib sqlite
    cargo test -p relora --no-default-features --features sqlite

# Test suite, no default features.
test-no-default:
    cargo test --workspace --no-default-features

# Macro compile probe (ignored by default; its own CI job).
macro-probe:
    cargo test -p relora-migrate --test macro_compile -- --ignored

# Rustdoc, warnings as errors.
doc:
    RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps

# Licence/bans/sources/advisories policy, all features.
deny:
    cargo deny --all-features check

# RustSec advisory scan of Cargo.lock (complements cargo-deny).
audit:
    cargo audit

# Unused dependencies in the workspace crates (benches/ excluded).
machete:
    cargo machete crates

# Spell check (config: _typos.toml, kept minimal).
typos:
    typos

# Docs gate: frontmatter, links, index, shims, line budgets.
check-docs:
    python3 scripts/check-docs.py

# Regenerate llms-full.txt from llms.txt + guides (never hand-edit it).
gen-llms:
    python3 scripts/gen-llms.py

# llms-full.txt drift gate: committed file must match its sources.
check-llms:
    python3 scripts/gen-llms.py --check

# Architecture gate: dependency allowlist, feature wiring, 500-line limit.
check-architecture:
    python3 scripts/check-architecture.py

# Install the pinned gate tools CI uses (just itself excluded).
install-tools:
    cargo install cargo-audit --version 0.23.0 --locked
    cargo install cargo-deny --version 0.22.3 --locked
    cargo install cargo-machete --version 0.10.1 --locked
    cargo install typos-cli --version 1.53.0 --locked

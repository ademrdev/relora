# Contributing to Relora

Thanks for your interest. Relora is young (0.1.x); bug reports with
reproductions, documentation fixes, and well-scoped features are all
valuable.

## Before you start

- For questions and design discussion, use
  [GitHub Discussions](https://github.com/ademrdev/relora/discussions).
- For bugs, open an issue with the bug template. Include your Relora
  version, backend (Postgres/SQLite + version), Rust version, and a
  minimal reproduction.
- For security issues, **do not open a public issue** — see
  [SECURITY.md](SECURITY.md).
- Large features: open a discussion first so the design can be agreed
  before you invest in code.

## Development setup

Setup, test databases and the exact gate commands live in
[docs/guides/development.md](docs/guides/development.md). Short
version: Rust is pinned in `rust-toolchain.toml` (MSRV policy: latest
stable); `just check` runs the full gate and mirrors CI; Postgres
tests need `RELORA_TEST_DATABASE_URL` pointing at a test-named
database and skip without it locally (CI always provides it); SQLite
tests need no service.

Contributors and AI agents changing Relora should also read
[AGENTS.md](AGENTS.md) (the short rulebook) and
[docs/README.md](docs/README.md) (project memory: decisions, state,
specs). The root README is for humans using Relora; plans and specs
belong in `docs/`.

## Code standards

These are enforced in CI and review:

- **Clippy pedantic.** No new unjustified `#[allow(clippy::…)]` to
  silence warnings (narrow, commented exceptions exist in a few
  places; test modules may allow the unwrap-family lints); fix the
  code or discuss changing the lint policy.
- **No `unwrap`/`expect`/`panic!` in library code** (tests may unwrap).
  Errors are typed (`relora_core::Error`, thiserror) and their `Display`
  must never include parameter or row values.
- **Tests are a hard requirement**, focused on correctness and edge
  cases, not coverage percentages. Every bug fix ships a regression test
  that fails before and passes after. Prefer real-database integration
  tests over mocks — Relora deliberately has no mock database.
- **Documentation and comments are required**: every public item
  documented, module docs explain the domain, comments explain *why*.
- **Files stay under ~500 lines where practical** (some existing modules
  exceed this and are being split), split by domain, not by layer.
- **Tracing** on execution paths with `skip_all` and explicit safe
  fields; never log values, secrets, or connection strings.
- **KISS/YAGNI**: the simplest design that solves the actual problem.
  No speculative abstraction.
- Raw SQL execution always requires an explicit `AssertSqlSafe`.

## Pull requests

- Keep PRs small and focused; one logical change per PR.
- Conventional-commit style messages (`feat:`, `fix:`, `docs:`, …).
- Update `CHANGELOG.md` under *Unreleased* for user-visible changes.
- CI must be green — `just check` locally is the same gate: fmt,
  clippy, tests (all + no-default features), Postgres/SQLite
  integration, rustdoc, cargo-deny, cargo-audit, cargo-machete,
  typos, and the docs/architecture checks.
- By contributing, you agree your contribution is dual-licensed under
  MIT OR Apache-2.0, matching the project license.

## Releases

Maintainers publish all crates together when a release is ready; please
do not ask for per-crate releases. Versioning follows semver with the
usual pre-1.0 caveat: breaking changes may land in minor releases and
are called out in the changelog. Process:
[docs/runbooks/release.md](docs/runbooks/release.md).

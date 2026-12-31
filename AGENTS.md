# AGENTS.md

Canonical instructions for anyone — human or agent — changing this
codebase. Vendor shims (`GEMINI.md`, `.github/muse-instructions.md`,
`.cursor/rules/agents.mdc`) only point here; never duplicate rules in
them. Detail lives in `docs/`; this file is the short, checkable rulebook.

Audiences: the root `README.md` is for humans evaluating and using
Relora; this file and `docs/` are for contributors and agents changing
Relora; `llms.txt`/`llms-full.txt` are for AI assistants writing code
that uses Relora. Keep each surface in its lane: no plan/spec
material in the README (≤320 lines, enforced), user guides in
`docs/guides/` are the source for `llms-full.txt` — never hand-edit
the generated file, run `just gen-llms` after editing guides or
`llms.txt` key facts. `llms.txt` links pin the release tag
(`v<workspace-version>`, never `main`; enforced by `check-docs`) so
each version's manual describes that version — bump the pins with
the version at release (see `docs/runbooks/release.md`).

## Read first (in order; stop when you have enough)

1. This file.
2. `docs/README.md` — index; read only docs whose "read when" matches.
3. `docs/state/current.md` — handoff: done, in progress, next, gaps.
4. The crate-level `//!` docs of any crate you edit.
5. Do not read all of `docs/` or the whole tree upfront.

## Non-negotiables

- Crate boundaries are the architecture (ADR 0001,
  `docs/reference/architecture.md`). `relora-core` depends on neither
  Tokio nor sqlx; drivers (`relora-postgres`, `relora-sqlite`) depend on
  core, never on each other; `relora-macros` stands alone; the `relora`
  facade re-exports and gates backends behind features.
- Values cross the driver boundary as `relora_core::Value`; errors are
  typed (`relora_core::Error`, thiserror) and sanitised — error display
  must never include parameter or row values (ADR 0002).
- Raw SQL executes only through an explicit `AssertSqlSafe`; parameters
  are always bound. A bare `&str` never executes (ADR 0003).
- Migrations are paired `.up.sql`/`.down.sql` files, checksum-validated,
  lock-guarded and explicit — never auto-applied on startup, never
  generated from model diffs (ADR 0004).
- No mock database. Tests use real Postgres/SQLite via `relora-test`
  isolation (ADR 0005).
- Tracing on execution paths with `skip_all` and explicit safe fields.
  Never log values, secrets or connection strings.
- MSRV is latest stable (ADR 0007); the toolchain is pinned in
  `rust-toolchain.toml`. All crates version and publish in lockstep
  (ADR 0006); breaking changes pre-1.0 land in minor releases and are
  called out in `CHANGELOG.md`.
- Dependency versions are declared once in root `[workspace.dependencies]`
  (internal and external, shared or single-crate); member manifests
  inherit with `workspace = true` and add only features/`optional`.
  A new dependency is still ask-first, and a new dependency edge must
  be added to the `check-architecture` allowlist deliberately.
- Never commit secrets. Never weaken a check or rule to make it pass;
  if a rule does not fit, change it here in the open, with the reason.

## The eight code-quality rules

1. **KISS** — simplest design that solves the actual problem; no crate,
   trait or abstraction unless it earns its place.
2. **YAGNI** — no speculative features, backends, config knobs or
   abstractions "for later". Deferred means deferred (see ADR 0008).
3. **500-line limit** per production source file, enforced
   mechanically by `just check-architecture` (the `docs / architecture`
   CI job): every `.rs` under `crates/*/src/**` is at most 500 lines
   total, inline tests included. Excluded exactly: purely-test files
   (`tests.rs` or under a `tests/` directory) and generated code (an
   `@generated` marker in the first five lines; none exist today).
   `relora-test` counts as production — it ships. Split by domain, not
   by layer; never compress code to stay under it.
4. **Documentation** — every public API documented (`missing_docs` and
   rustdoc warnings are errors in CI); decisions recorded in
   `docs/decisions/`; comments explain why, not what.
5. **Tests** — everything that can meaningfully break, one behaviour per
   test, isolated and deterministic, happy path + boundaries + errors,
   real-database integration over mocks, every bug fix ships a
   regression test that fails before and passes after, property-based
   tests where invariants matter. Property tests live beside the code
   in `tests/property.rs`, state the invariant precisely, bound their
   case count, and commit any generated `proptest-regressions/` files
   (never gitignore them) so a found counterexample replays forever.
6. **Observability** — tracing spans at execution boundaries with safe,
   explicit fields; errors carry diagnostic context without leaking
   data values.
7. **Production code never panics** — no `panic!`, `unwrap`, `expect`,
   `todo!`, `unimplemented!` or panicking indexing in library code.
   Typed errors handled at the boundary. Tests are exempt.
8. **Strict Clippy** — pedantic plus `unwrap_used`/`expect_used`/`panic`
   lints, warnings are errors in CI. Exceptions are narrow local
   `#[allow(...)]` with a written reason, never blanket disables.

## Commands (exact; from repository root)

`just check` is the full gate and mirrors CI exactly; every CI job
runs one of these recipes. Run it before claiming a change is done.

```sh
just check              # full gate: everything below
just fmt                # cargo fmt --all --check
just clippy             # clippy pedantic, -D warnings, all targets/features
just test               # cargo test --workspace --all-features
just test-postgres      # explicit Postgres targets; URL env required
just test-sqlite        # explicit SQLite targets + SQLite-only facade
just test-no-default    # cargo test --workspace --no-default-features
just doc                # rustdoc, -D warnings
just deny               # cargo deny --all-features check
just audit              # cargo audit (RustSec)
just machete            # cargo machete crates benches (unused deps)
just typos              # spell check
just check-docs         # frontmatter, links, index, shims, line budgets
just gen-llms           # regenerate llms-full.txt from guides
just check-llms         # llms-full.txt drift gate
just check-architecture # exact dependency allowlist + feature wiring
just macro-probe        # macro compile probe (ignored by default)
just check-benches      # compile-check benches/ (weekly CI; not in just check)
```

The underlying commands, tool installation and gate rationale live in
`docs/guides/development.md`. A new dependency edge fails
`check-architecture` until it is added there deliberately — that is
the ask-first rule made mechanical, not an obstacle to route around.

Postgres tests need a real Postgres: point `RELORA_TEST_DATABASE_URL`
at a database whose name has a `test` segment (`test`, `test_*`, `*_test`;
e.g. `relora_test`). Without it those tests skip silently locally; CI
always provides it, so a local green run without it proves less. SQLite
tests need no service. See `docs/guides/development.md`.

## Placement rules (do this, not that)

- `relora-core`: model metadata, values, conditions, SQL generation,
  dialect abstraction, `Executor` boundary, typed error. No Tokio, no
  sqlx, no backend types.
- `relora-postgres` / `relora-sqlite`: pool + transaction types
  implementing `Executor`, value encode/decode, error mapping. Backend
  SQL differences are named in core's dialect module, not scattered.
- `relora-macros`: `#[derive(Model)]`, `#[derive(TextEnum)]`,
  `migrations!` embedding. Generated code refers to `<crate>::core::...`.
- `relora-migrate`: migration discovery, markers, checksum/locking,
  execution for both backends behind features.
- `relora-cli`: the `relora` binary — migration commands and schema-drift
  `check` (exit 0 ok, 1 drift, 2 check failed). Thin over the libraries.
- `relora-test`: real-database test isolation, factories, recording
  executor. Test support only; never a runtime dependency of other crates.
- `relora` facade: re-exports, backend features (`postgres` default,
  `sqlite` additive), guides. New user-facing API lands here or is
  re-exported here deliberately, not by accident.
- `benches/` sits outside the workspace; it is evidence, not product.
  Compile-checked weekly/on demand (`just check-benches`), never run
  in CI; machete covers it, deny/audit do not, by design (see
  BENCHMARKS.md).

## Docs protocol

- Kinds: `docs/decisions/` (ADRs), `specs/NNNN-feature/`
  (spec/plan/tasks), `guides/`, `reference/`, `runbooks/`, `research/`,
  `state/current.md`, `templates/`. No `docs/memory/`.
- Same change: code + tests + docs. New doc = index line in
  `docs/README.md` + frontmatter (title, kind, status, created, updated).
  Decision = ADR before/with code; supersede, never silently edit an
  accepted ADR (typo/link fixes excepted).
- Rewrite `docs/state/current.md` at handoff (≤100 lines); history lives
  in git. Durable learnings go in the repo, not chat memory.
- The root README stays human-first; spec/plan/design material belongs
  in `docs/`, linked from the README, never inlined into it.

## Ask first / never

- Ask before: adding a dependency, a new crate or backend, public API
  breaks, MSRV or licence changes, weakening any rule or check here.
- Conflicting or stale docs: stop and report the conflict; do not
  silently pick one.
- Report commands actually run and their results; never claim a gate
  passed that you did not run. A skipped Postgres test is not a pass.

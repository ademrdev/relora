---
title: Documentation index
kind: reference
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Documentation index

> Project memory for humans and AI agents changing Relora. Read this
> index, then only the documents whose "read when" matches your task.
> Rules live in `AGENTS.md` at the repository root; this index is the
> map. Humans evaluating or using Relora should start at the root
> `README.md` instead.

## State

- [Current state](state/current.md): Handoff: done, in progress, next, gaps — read when: starting any task. Status: current.

## Decisions (ADRs)

- [0001. Core is runtime- and sqlx-agnostic; backends implement Executor](decisions/0001-core-runtime-agnostic-executor-boundary.md): Core boundary and dependency direction — read when: touching crate boundaries. Status: accepted.
- [0002. sqlx driver foundation, Value boundary, sanitised typed errors](decisions/0002-sqlx-foundation-value-boundary-sanitised-errors.md): Driver foundation and error contract — read when: touching drivers, values or errors. Status: accepted.
- [0003. Raw SQL only via explicit AssertSqlSafe](decisions/0003-raw-sql-only-via-assertsqlsafe.md): Raw-SQL escape hatch rules — read when: adding raw SQL surface. Status: accepted.
- [0004. Paired up/down migrations, checksum and locking, explicit execution](decisions/0004-paired-migrations-checksum-locking-explicit.md): Migration guarantees — read when: changing migrations. Status: accepted.
- [0005. No mock database; relora-test gives isolated real databases](decisions/0005-no-mock-database-real-test-isolation.md): Testing philosophy — read when: writing or changing tests. Status: accepted.
- [0006. Facade crate with backend features; lockstep versioning](decisions/0006-facade-features-lockstep-versioning.md): Entry point, features, releases — read when: touching features or versioning. Status: accepted.
- [0007. MSRV policy is latest stable](decisions/0007-msrv-latest-stable.md): Toolchain policy — read when: bumping Rust or dependencies. Status: accepted.
- [0008. MySQL evaluated and deliberately deferred](decisions/0008-mysql-evaluated-and-deferred.md): Why there is no MySQL backend — read when: asked about MySQL or new backends. Status: accepted.
- [0009. AI-agent documentation standard and three audiences](decisions/0009-ai-agent-documentation-standard.md): AGENTS.md + docs/ + human README + llms.txt — read when: changing docs or agent rules. Status: accepted.

## Specs

- [Spec 0001: Template-standard organisation pass](specs/0001-template-standard/spec.md): Problem, goals, acceptance criteria — read when: understanding why the repository is being reorganised. Status: accepted.
- [Plan 0001: Template-standard organisation pass](specs/0001-template-standard/plan.md): Eight-PR sequence, risks, verification — read when: picking up the next PR. Status: accepted.
- [Tasks 0001: Template-standard organisation pass](specs/0001-template-standard/tasks.md): Checklist and pending decisions — read when: checking programme completeness. Status: accepted.

## Guides

User guides below are also the source for `llms-full.txt`
(regenerate with `just gen-llms` after editing them).

- [Models, CRUD and queries](guides/models-and-queries.md): Install, derive attributes, connect, CRUD, query builder, raw SQL, errors — read when: writing or documenting user-facing model/query code. Status: accepted.
- [Relations and eager loading](guides/relations.md): Declare relations, batched include, lazy accessors, limits — read when: touching relations. Status: accepted.
- [Migrations and the CLI](guides/migrations.md): Paired SQL migrations, CLI commands, embedding — read when: touching migrations or the CLI. Status: accepted.
- [Transactions, retry and timeouts](guides/transactions.md): Closure transactions, savepoints, retry, cancellation — read when: touching transactions. Status: accepted.
- [Aggregates, joins and streaming](guides/aggregates-joins-streaming.md): Typed aggregates, group_by/HAVING, joins, streaming — read when: touching those builder surfaces. Status: accepted.
- [Schema-drift checking](guides/schema-check.md): Manifest workflow, relora check exit codes — read when: touching schema check. Status: accepted.
- [Testing with relora-test](guides/testing.md): Real-database test isolation — read when: writing user-facing tests or test support. Status: accepted.
- [Development setup and gates](guides/development.md): Toolchain, test databases, exact gate commands — read when: setting up or verifying a change. Status: accepted.

## Reference

- [Architecture reference: crate map and dependency rules](reference/architecture.md): Crate map, dependency direction, placement — read when: placing code or adding a crate. Status: accepted.
- [Backends reference](reference/backends.md): Postgres vs SQLite feature matrix and dialect differences — read when: documenting backend behaviour. Status: accepted.
- [Limitations, deferred items and type notes](reference/limitations.md): What is not implemented, type gotchas — read when: answering "does Relora support X". Status: accepted.

## Research

- [Research index](research/README.md): Where research summaries live; none recorded yet — read when: recording research. Status: accepted.

## Runbooks

- [Runbook: release](runbooks/release.md): Lockstep publish process and rollback — read when: cutting a release. Status: accepted.

## Templates

- [Template: ADR (decision record)](templates/adr.md): ADR template (MADR-lite) — read when: recording a decision. Status: template.
- [Template: guide (how-to)](templates/guide.md): Guide template — read when: writing a how-to. Status: template.
- [Template: research summary](templates/research.md): Research summary template — read when: recording research. Status: template.
- [Template: feature spec](templates/spec.md): Feature spec/plan/tasks template — read when: specifying a feature. Status: template.

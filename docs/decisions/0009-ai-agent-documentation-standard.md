---
title: 0009. AI-agent documentation standard and three audiences
kind: adr
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# 0009. AI-agent documentation standard and three audiences

## Context

Development now routinely involves AI agents writing code, and users
routinely ask AI assistants to write code using libraries like Relora.
Humans infer rules from example and structure; agents hallucinate
without explicit rules, and documenting every decision in code comments
pollutes the code. One document cannot serve every reader: Relora's
README had become a spec/plan hybrid that served evaluating humans
worst. The same standard was adopted for the rust-sveltekit-starter
template (its ADR 0014); this record applies it here.

## Decision

Three audiences, three surfaces, kept in their lanes:

- **Humans evaluating and using Relora** → root `README.md`, human-first:
  decide quickly, try quickly. Spec/plan/design material does not belong
  in it; it lives in `docs/` and is linked.
- **Contributors and agents changing Relora** → canonical short
  `AGENTS.md` (≤~180 lines: read-first protocol, non-negotiables, eight
  rules, exact commands, placement rules, docs protocol, ask-first
  triggers) plus `docs/` as project memory: index with "read when",
  `state/current.md` handoff (≤100 lines, rewritten), `decisions/`
  ADRs, `specs/`, `guides/`, `reference/`, `runbooks/`, `research/`,
  `templates/`, common frontmatter. Thin vendor shims (`GEMINI.md`,
  `.github/muse-instructions.md`, `.cursor/rules/agents.mdc`) point
  at `AGENTS.md` and contain no rules.
- **AI assistants writing code that uses Relora** → `llms.txt` index
  plus generated `llms-full.txt` usage manual. Planned as PR 4 of spec
  0001; until it lands, the README and docs.rs are the fallback.

Same-change rule: code + tests + docs together; supersede ADRs, never
silently edit accepted ones; stale or conflicting docs are reported,
not silently resolved by picking one. Enforcement (frontmatter, links,
index completeness, line budgets, architecture allowlist) is added in
CI by spec 0001 PR 2 — prose alone is not the enforcement mechanism.

## Considered options

- One comprehensive README for everyone: rejected; it is what Relora
  had, and it failed the human reader first.
- Vendor-native agent memory as canonical: rejected; it strands
  knowledge when switching agents.
- Long exhaustive `AGENTS.md`: rejected; detail belongs in `docs/`,
  linked from the short rulebook.

## Consequences

A fresh agent can explain the architecture, run the gates and make a
small change from the repository alone; validate periodically with that
switching test. Documentation becomes maintained surface area with
owners and budgets, not an afterthought.

## Confirmation

This PR lands `AGENTS.md`, shims and `docs/`; spec 0001 tracks the
remaining enforcement and `llms.txt` work.

---
title: Template: ADR (decision record)
kind: template
status: template
created: 2026-12-31
updated: 2026-12-31
---

# Template: ADR (decision record)

Copy to `docs/decisions/NNNN-short-title.md` (next free number, never
reuse), fill every section, add an index line in `docs/README.md`.
Supersede old ADRs with a new one; never silently edit an accepted ADR.

```markdown
---
title: NNNN. Short decision title
kind: adr
status: proposed
created: YYYY-MM-DD
updated: YYYY-MM-DD
---

# NNNN. Short decision title

## Context

Forces at play, value-neutral. What problem, what constraints?

## Decision

We will ... (the choice, stated plainly enough to check compliance).

## Considered options

- Option A: rejected because ...
- Option B: rejected because ...

## Consequences

Good, bad and neutral results, including what gets harder.

## Confirmation

How compliance is checked: command, test, CI job or review rule.
```

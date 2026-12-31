---
title: Template: feature spec
kind: template
status: template
created: 2026-12-31
updated: 2026-12-31
---

# Template: feature spec

Copy to `docs/specs/NNNN-feature-name/` as `spec.md`, `plan.md` and
`tasks.md` (merge plan+tasks for small features). Spec is what/why
with no tech choices; plan is how; tasks are the checklist. Add index
lines in `docs/README.md`.

```markdown
---
title: Spec NNNN: Feature name
kind: spec
status: draft
created: YYYY-MM-DD
updated: YYYY-MM-DD
---

# Spec NNNN: Feature name

## Problem

Who has what problem, and how do we know?

## Goals / Non-goals

- Goal: ...
- Non-goal: ... (explicitly out of scope)

## Acceptance criteria

- WHEN <condition> THE SYSTEM SHALL <behaviour>.

## Open questions

- Unresolved points; do not bury decisions here, ADR them.
```

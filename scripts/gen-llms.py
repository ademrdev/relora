#!/usr/bin/env python3
"""Generate llms-full.txt from llms.txt key facts + user guides.

Stdlib only. The guides under docs/guides/ and docs/reference/ are
the source of truth; llms-full.txt is a committed generated artifact
so an AI assistant can fetch one complete usage manual. Never edit
llms-full.txt by hand: edit the guides, then run `just gen-llms`.
`--check` fails (exit 1) when the committed file drifts from the
sources; CI runs it in the docs / architecture job.
"""

from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "llms-full.txt"

# Curated source order: the manual reads top to bottom as a tutorial
# then reference. Adding a user guide means adding it here and to
# llms.txt in the same change.
SOURCES = (
    "docs/guides/models-and-queries.md",
    "docs/guides/relations.md",
    "docs/guides/migrations.md",
    "docs/guides/transactions.md",
    "docs/guides/aggregates-joins-streaming.md",
    "docs/guides/schema-check.md",
    "docs/guides/testing.md",
    "docs/reference/backends.md",
    "docs/reference/limitations.md",
)

HEADER = """# Relora — complete usage manual

> GENERATED FILE — do not edit. Source: llms.txt key facts plus the
> guides listed at the end of this header. Regenerate with
> `just gen-llms`; CI fails when this file drifts from its sources.
>
> Relora is an async-first Rust ORM for Postgres and SQLite: plain
> structs with `#[derive(Model)]`, a typed query builder, Active
> Record convenience, explicit batched relation loading, and paired
> SQL-file migrations. Version 0.1.2, early development.

"""

ANTI_PATTERNS = """
## What not to write (anti-patterns)

- Do not assume lazy loading: relation fields do not exist and
  nothing loads implicitly. Declare relations on the struct and load
  with `include` (lists) or a lazy accessor (one parent).
- Do not assume schema sync: Relora never creates or alters tables
  from models. Write paired `.up.sql`/`.down.sql` migrations and run
  them explicitly.
- Do not interpolate values into SQL strings. Use the typed builder,
  or raw SQL through `AssertSqlSafe` with bound parameters.
- Do not invent backends or features: no MySQL, no composite primary
  keys, no `NUMERIC`/`Decimal` columns, no multi-column `GROUP BY`,
  no second join per query, no per-relation filters/limits.
- Do not mock the database in tests; use `relora-test` against a
  real Postgres or SQLite.
- Do not parse error message text; match `relora::Error` variants or
  use `kind()` / `is_retryable()`.
- Do not call an included-relation accessor without `include` in
  the query; that is a compile error by design — add the include.
"""


def strip_frontmatter(text: str) -> str:
    if text.startswith("---\n"):
        end = text.find("\n---", 4)
        if end != -1:
            return text[end + 4:].lstrip("\n")
    return text


def key_facts() -> str:
    """The prose before the first H2 in llms.txt (summary + facts)."""
    text = (ROOT / "llms.txt").read_text(encoding="utf-8")
    lines = text.splitlines()
    # Drop the H1; keep blockquote summary and key-facts prose.
    body = []
    for line in lines[1:]:
        if line.startswith("## "):
            break
        body.append(line)
    return "\n".join(body).strip() + "\n"


def generate() -> str:
    parts = [HEADER, "## Key facts\n\n", key_facts(), "\n"]
    for source in SOURCES:
        text = (ROOT / source).read_text(encoding="utf-8")
        parts.append(strip_frontmatter(text).rstrip() + "\n\n")
    parts.append(ANTI_PATTERNS.strip() + "\n")
    return "".join(parts)


def main() -> int:
    generated = generate()
    if "--check" in sys.argv[1:]:
        current = OUTPUT.read_text(encoding="utf-8") if OUTPUT.exists() else ""
        if current != generated:
            print(
                "gen-llms: llms-full.txt is stale; run `just gen-llms` "
                "and commit the result"
            )
            return 1
        print("gen-llms: llms-full.txt up to date")
        return 0
    OUTPUT.write_text(generated, encoding="utf-8")
    print(f"gen-llms: wrote llms-full.txt ({len(generated)} bytes)")
    return 0


if __name__ == "__main__":
    sys.exit(main())

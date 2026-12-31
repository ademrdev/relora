#!/usr/bin/env python3
"""Documentation checks: frontmatter, links, index, shims, line budgets.

Stdlib only. Run from anywhere; paths resolve from the repository root
(the parent of this script's directory). Exit 1 with every violation
listed, exit 0 when clean. The standard being enforced is ADR 0009
(docs/decisions/0009-ai-agent-documentation-standard.md): short
AGENTS.md, docs/ as project memory, thin vendor shims.
"""

from __future__ import annotations

import re
import sys
from datetime import date
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DOCS = ROOT / "docs"

REQUIRED_FIELDS = ("title", "kind", "status", "created", "updated")
KINDS = {
    "adr", "spec", "guide", "reference", "runbook", "research",
    "state", "template",
}
STATUSES = {
    "draft", "proposed", "accepted", "implemented", "current",
    "deprecated", "superseded", "rejected", "template",
}
# kind must match the directory the doc lives in, so a doc cannot be
# filed under the wrong kind by accident.
KIND_BY_DIR = {
    "decisions": "adr",
    "specs": "spec",
    "guides": "guide",
    "reference": "reference",
    "runbooks": "runbook",
    "research": "research",
    "state": "state",
    "templates": "template",
}
# Templates carry copy-me skeletons whose placeholder links are not
# meant to resolve; they are exempt from the link check only.
LINK_EXEMPT_PREFIXES = ("docs/templates/",)

SHIMS = ("GEMINI.md", ".github/muse-instructions.md", ".cursor/rules/agents.mdc")
SHIM_MAX_LINES = 20
# Words that would mean a shim has started duplicating rules.
SHIM_FORBIDDEN = ("unwrap", "clippy", "machete", "yagni", "kiss", "500-line")
# Always-read files stay token-cheap.
LINE_BUDGETS = {
    "AGENTS.md": 180,
    "docs/state/current.md": 100,
    # Root README is for humans: decide in 2 minutes, try in 5.
    # Depth belongs in docs/, linked not inlined (ADR 0009).
    "README.md": 320,
}
CRATE_README_MAX_LINES = 80

LINK_RE = re.compile(r"\[[^\]]*\]\(([^)\s]+)(?:\s+\"[^\"]*\")?\)")


def workspace_version() -> str | None:
    """`[workspace.package] version` from the root Cargo.toml."""
    cargo = ROOT / "Cargo.toml"
    if not cargo.exists():
        return None
    in_package = False
    for line in cargo.read_text(encoding="utf-8").splitlines():
        stripped = line.strip()
        if stripped.startswith("["):
            in_package = stripped == "[workspace.package]"
        elif in_package:
            match = re.match(r'version\s*=\s*"([^"]+)"', stripped)
            if match:
                return match.group(1)
    return None
FENCE_RE = re.compile(r"^```.*?^```", re.MULTILINE | re.DOTALL)


def rel(path: Path) -> str:
    return path.relative_to(ROOT).as_posix()


def parse_frontmatter(text: str) -> dict[str, str] | None:
    if not text.startswith("---\n"):
        return None
    end = text.find("\n---", 4)
    if end == -1:
        return None
    fields: dict[str, str] = {}
    for line in text[4:end].splitlines():
        if ":" in line and not line.startswith((" ", "\t", "-")):
            key, _, value = line.partition(":")
            fields[key.strip()] = value.strip().strip("\"'")
    return fields


def check_frontmatter(path: Path, text: str, errors: list[str]) -> None:
    name = rel(path)
    fields = parse_frontmatter(text)
    if fields is None:
        errors.append(f"{name}: missing frontmatter block")
        return
    for field in REQUIRED_FIELDS:
        if not fields.get(field):
            errors.append(f"{name}: frontmatter missing '{field}'")
    kind = fields.get("kind", "")
    if kind and kind not in KINDS:
        errors.append(f"{name}: unknown kind '{kind}' (allowed: {sorted(KINDS)})")
    status = fields.get("status", "")
    if status and status not in STATUSES:
        errors.append(
            f"{name}: unknown status '{status}' (allowed: {sorted(STATUSES)})"
        )
    # The index itself is kind: reference; everything else must match
    # its directory.
    if path != DOCS / "README.md" and kind in KINDS:
        top = path.relative_to(DOCS).parts[0]
        expected = KIND_BY_DIR.get(top)
        if expected is None:
            errors.append(f"{name}: unknown docs/ directory '{top}'")
        elif kind != expected:
            errors.append(
                f"{name}: kind '{kind}' does not match directory "
                f"'docs/{top}/' (expected '{expected}')"
            )
    for field in ("created", "updated"):
        value = fields.get(field, "")
        if value:
            try:
                date.fromisoformat(value)
            except ValueError:
                errors.append(f"{name}: frontmatter '{field}' is not YYYY-MM-DD: {value!r}")


def check_links(path: Path, text: str, errors: list[str]) -> None:
    name = rel(path)
    if name.startswith(LINK_EXEMPT_PREFIXES):
        return
    body = FENCE_RE.sub("", text)
    for target in LINK_RE.findall(body):
        if target.startswith(("http://", "https://", "mailto:", "#")):
            continue
        target_path = target.split("#", 1)[0]
        if not target_path:
            continue
        resolved = (path.parent / target_path).resolve()
        if not resolved.exists():
            errors.append(f"{name}: broken link -> {target}")


def shim_body(text: str) -> str:
    """Shim text minus any vendor frontmatter, normalised."""
    if text.startswith("---\n"):
        end = text.find("\n---", 4)
        if end != -1:
            text = text[end + 4:]
    return "\n".join(line.rstrip() for line in text.strip().splitlines())


def main() -> int:
    errors: list[str] = []
    if not DOCS.is_dir():
        print("check-docs: docs/ directory missing")
        return 1

    doc_files = sorted(DOCS.rglob("*.md"))
    for path in doc_files:
        text = path.read_text(encoding="utf-8")
        check_frontmatter(path, text, errors)
        check_links(path, text, errors)

    # Index completeness: every doc except the index itself is linked
    # from docs/README.md, and every index link exists (link check).
    index = DOCS / "README.md"
    if not index.exists():
        errors.append("docs/README.md: index missing")
    else:
        index_text = index.read_text(encoding="utf-8")
        linked = {
            (DOCS / t.split("#", 1)[0]).resolve()
            for t in LINK_RE.findall(FENCE_RE.sub("", index_text))
            if not t.startswith(("http://", "https://", "mailto:", "#"))
        }
        for path in doc_files:
            if path == index:
                continue
            if path.resolve() not in linked:
                errors.append(f"docs/README.md: {rel(path)} is not listed in the index")

    # Root-level docs that carry links into docs/.
    for extra in ("README.md", "AGENTS.md", "CONTRIBUTING.md"):
        path = ROOT / extra
        if path.exists():
            check_links(path, path.read_text(encoding="utf-8"), errors)
        else:
            errors.append(f"{extra}: missing")

    # Shim sync: thin pointers to AGENTS.md, identical bodies, no
    # duplicated rules.
    bodies: dict[str, str] = {}
    for shim in SHIMS:
        path = ROOT / shim
        if not path.exists():
            errors.append(f"{shim}: vendor shim missing")
            continue
        text = path.read_text(encoding="utf-8")
        bodies[shim] = shim_body(text)
        if "AGENTS.md" not in text:
            errors.append(f"{shim}: shim does not reference AGENTS.md")
        lines = len(text.splitlines())
        if lines > SHIM_MAX_LINES:
            errors.append(
                f"{shim}: shim is {lines} lines (max {SHIM_MAX_LINES}); "
                "rules belong in AGENTS.md"
            )
        lowered = text.lower()
        for word in SHIM_FORBIDDEN:
            if word in lowered:
                errors.append(
                    f"{shim}: shim mentions '{word}'; duplicated rules "
                    "belong in AGENTS.md"
                )
    if len(set(bodies.values())) > 1:
        errors.append(
            "vendor shims have diverged: bodies of "
            + ", ".join(sorted(bodies))
            + " must be identical pointers to AGENTS.md"
        )

    for name, budget in LINE_BUDGETS.items():
        path = ROOT / name
        if not path.exists():
            errors.append(f"{name}: missing")
            continue
        lines = len(path.read_text(encoding="utf-8").splitlines())
        if lines > budget:
            errors.append(f"{name}: {lines} lines exceeds budget of {budget}")

    # Crate READMEs: short, crate-specific, never identical copies.
    crate_readmes = sorted((ROOT / "crates").glob("*/README.md"))
    seen: dict[str, str] = {}
    for path in crate_readmes:
        text = path.read_text(encoding="utf-8")
        lines = len(text.splitlines())
        if lines > CRATE_README_MAX_LINES:
            errors.append(
                f"{rel(path)}: {lines} lines exceeds crate README "
                f"budget of {CRATE_README_MAX_LINES}"
            )
        if text in seen:
            errors.append(
                f"{rel(path)}: identical to {seen[text]}; crate "
                "READMEs must be crate-specific"
            )
        seen[text] = rel(path)
        check_links(path, text, errors)

    # llms.txt format sanity (llmstxt.org): H1, blockquote summary,
    # H2 sections whose entries are described links; local raw-GitHub
    # links into this repo must resolve to real files. Links are
    # pinned to the release tag v<workspace-version> (never main), so
    # an AI assistant reading a version's llms.txt gets that version's
    # guides; the docs.rs link is versioned for the same reason. The
    # release runbook bumps the pins with the version.
    llms = ROOT / "llms.txt"
    if not llms.exists():
        errors.append("llms.txt: missing")
    else:
        lines = llms.read_text(encoding="utf-8").splitlines()
        if not lines or not lines[0].startswith("# "):
            errors.append("llms.txt: first line must be an H1")
        if not any(line.startswith("> ") for line in lines[:10]):
            errors.append("llms.txt: missing blockquote summary near top")
        in_section = False
        version = workspace_version()
        if version is None:
            errors.append(
                "llms.txt: cannot read [workspace.package] version "
                "from Cargo.toml to verify link pins"
            )
            version = ""
        raw_prefix = (
            f"https://raw.githubusercontent.com/ademrdev/relora/v{version}/"
        )
        raw_any = "https://raw.githubusercontent.com/ademrdev/relora/"
        docs_rs = f"https://docs.rs/relora/{version}/"
        for target in LINK_RE.findall("\n".join(lines)):
            if target.startswith(raw_any) and not target.startswith(raw_prefix):
                errors.append(
                    f"llms.txt: raw link not pinned to v{version}: {target}"
                )
            if target.startswith("https://docs.rs/relora") and not (
                target.startswith(docs_rs)
                or target == f"https://docs.rs/relora/{version}"
            ):
                errors.append(
                    f"llms.txt: docs.rs link not versioned to "
                    f"{version}: {target}"
                )
        for line in lines:
            if line.startswith("## "):
                in_section = True
            elif in_section and line.startswith("- "):
                if not re.match(r"- \[[^\]]+\]\([^)]+\): ", line):
                    errors.append(
                        f"llms.txt: section entry is not a described "
                        f"link: {line!r}"
                    )
                for target in LINK_RE.findall(line):
                    if target.startswith(raw_prefix):
                        local = ROOT / target[len(raw_prefix):]
                        if not local.exists():
                            errors.append(
                                f"llms.txt: link to missing file {target}"
                            )

    if errors:
        print(f"check-docs: {len(errors)} violation(s)")
        for error in errors:
            print(f"  - {error}")
        return 1
    print(f"check-docs: ok ({len(doc_files)} docs, index complete, shims in sync)")
    return 0


if __name__ == "__main__":
    sys.exit(main())

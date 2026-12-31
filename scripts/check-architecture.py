#!/usr/bin/env python3
"""Architecture checks: crate dependency allowlist, feature wiring,
and the 500-line production file limit.

Stdlib only, plus `cargo metadata --no-deps` for the actual graph.
Exit 1 with every violation listed, exit 0 when clean.

The allowlist below is the dependency graph as it stands, derived from
`cargo metadata` when this check was added (spec 0001 PR 2). It is
deliberately exact — workspace and external, normal/dev/build — so
*any* new dependency edge fails here first and must be added to this
file deliberately, in the open, with the reason in the PR. That is the
point: adding a dependency is an ask-first decision (AGENTS.md), and
crate boundaries are the architecture (ADR 0001,
docs/reference/architecture.md):

- relora-core depends on neither Tokio nor sqlx, and on no sibling.
- Drivers (relora-postgres, relora-sqlite) depend on core, never on
  each other.
- relora-macros stands alone (proc-macro tooling only).
- relora-test is test support; no runtime crate depends on it.
- The relora facade wires backends behind features; feature wiring is
  checked exactly too, so a backend cannot become unconditional by
  accident.

The 500-line limit (AGENTS.md rule 3) is checked mechanically here
since spec 0001 PR 6 split the last oversized files: every `.rs`
file under `crates/*/src/**` must be at most 500 lines total,
including any inline tests. Excluded, exactly: purely-test files
(named `tests.rs`, or under a `tests/` directory) and generated
code (a file whose first five lines carry an `@generated` marker;
none exist today — the marker is the deliberate, greppable opt-out
if generated code ever lands in `src/`). `relora-test` counts as
production: it ships. Split by domain; never compress code to fit.
"""

from __future__ import annotations

import json
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Exact dependency allowlist per workspace crate, by dependency kind
# ("normal" is cargo metadata's null kind). Renamed dependencies are
# checked by their real package name.
ALLOW: dict[str, dict[str, set[str]]] = {
    "relora": {
        "normal": {
            "relora-core", "relora-macros", "relora-migrate",
            "relora-postgres", "relora-sqlite",
        },
        "dev": {"serde_json", "tokio", "uuid"},
        "build": set(),
    },
    "relora-cli": {
        "normal": {
            "relora-core", "relora-migrate", "relora-postgres",
            "relora-sqlite", "sqlx", "tokio", "tracing-subscriber",
        },
        "dev": {"serde_json", "tokio"},
        "build": set(),
    },
    "relora-core": {
        "normal": {"futures-core", "jiff", "serde_json", "thiserror", "uuid"},
        # proptest: dev-only property tests (spec 0001 PR 7).
        "dev": {"proptest", "serde_json"},
        "build": set(),
    },
    "relora-macros": {
        "normal": {"proc-macro2", "quote", "syn"},
        "dev": set(),
        "build": set(),
    },
    "relora-migrate": {
        "normal": {
            "relora-macros", "sha2", "sqlx", "thiserror", "tokio", "tracing",
        },
        # proptest: dev-only property tests (spec 0001 PR 7).
        "dev": {"proptest", "tokio"},
        "build": set(),
    },
    "relora-postgres": {
        "normal": {
            "jiff", "relora-core", "serde_json", "sqlx", "tokio",
            "tracing", "uuid",
        },
        "dev": {"serde_json", "tokio"},
        "build": set(),
    },
    "relora-sqlite": {
        "normal": {
            "jiff", "relora-core", "serde_json", "sqlx", "tokio",
            "tracing", "uuid",
        },
        "dev": {"relora-macros", "serde_json", "sqlx", "tokio", "uuid"},
        "build": set(),
    },
    "relora-test": {
        "normal": {
            "relora-core", "relora-migrate", "relora-postgres",
            "relora-sqlite", "sqlx",
        },
        "dev": {"relora-macros", "tokio"},
        "build": set(),
    },
}

# Exact feature wiring. Backend features must keep enabling exactly
# their driver (and the matching migrate/sqlx features); a SQLite-only
# build must pull no Postgres driver or TLS stack, and vice versa
# (docs/reference/architecture.md).
FEATURES: dict[str, dict[str, list[str]]] = {
    "relora": {
        "default": ["postgres"],
        "postgres": ["dep:relora-postgres", "relora-migrate/postgres"],
        "sqlite": ["dep:relora-sqlite", "relora-migrate/sqlite"],
    },
    "relora-cli": {
        "default": ["postgres", "sqlite"],
        "postgres": [
            "dep:relora-postgres", "relora-migrate/postgres",
            "sqlx/postgres", "sqlx/tls-rustls-ring-webpki",
        ],
        "sqlite": [
            "dep:relora-sqlite", "relora-migrate/sqlite",
            "sqlx/sqlite-bundled",
        ],
    },
    "relora-core": {},
    "relora-macros": {},
    "relora-migrate": {
        "default": ["postgres", "sqlite"],
        "postgres": ["sqlx/postgres", "sqlx/tls-rustls-ring-webpki"],
        "sqlite": ["sqlx/sqlite-bundled"],
    },
    "relora-postgres": {},
    "relora-sqlite": {},
    "relora-test": {
        "default": ["postgres", "sqlite"],
        "postgres": [
            "dep:relora-postgres", "relora-migrate/postgres",
            "sqlx/postgres", "sqlx/tls-rustls-ring-webpki",
        ],
        "sqlite": [
            "dep:relora-sqlite", "relora-migrate/sqlite",
            "sqlx/sqlite-bundled",
        ],
    },
}

# Named rules, checked explicitly so the failure message says which
# boundary broke instead of only "not in allowlist".
NAMED_RULES = [
    ("relora-core", {"tokio", "sqlx"},
     "relora-core must depend on neither Tokio nor sqlx (ADR 0001)"),
    ("relora-postgres", {"relora-sqlite"},
     "drivers must never depend on each other (ADR 0001)"),
    ("relora-sqlite", {"relora-postgres"},
     "drivers must never depend on each other (ADR 0001)"),
]


MAX_LINES = 500


def check_line_limit(errors: list[str]) -> int:
    """500-line gate (see module docstring for the exclusion rule).

    Returns how many production files were checked.
    """
    checked = 0
    for path in sorted(ROOT.glob("crates/*/src/**/*.rs")):
        rel = path.relative_to(ROOT)
        if path.name == "tests.rs" or "tests" in rel.parts:
            continue
        lines = path.read_text(encoding="utf-8").splitlines()
        if any("@generated" in line for line in lines[:5]):
            continue
        checked += 1
        if len(lines) > MAX_LINES:
            errors.append(
                f"{rel}: {len(lines)} lines, over the {MAX_LINES}-line "
                "production file limit (AGENTS.md rule 3); split it by "
                "domain into submodules — do not compress code to fit"
            )
    return checked


def load_metadata(errors: list[str]) -> dict | None:
    cargo = shutil.which("cargo") or str(Path.home() / ".cargo" / "bin" / "cargo")
    if not Path(cargo).exists():
        errors.append("cargo not found on PATH or in ~/.cargo/bin; check skipped")
        return None
    try:
        out = subprocess.run(
            [cargo, "metadata", "--no-deps", "--format-version", "1"],
            cwd=ROOT, capture_output=True, text=True, timeout=120,
        )
    except (FileNotFoundError, subprocess.TimeoutExpired) as exc:
        errors.append(f"cargo metadata could not run ({exc}); check skipped")
        return None
    if out.returncode != 0:
        errors.append(f"cargo metadata failed: {out.stderr.strip()[:500]}")
        return None
    return json.loads(out.stdout)


def main() -> int:
    errors: list[str] = []
    checked_files = check_line_limit(errors)
    metadata = load_metadata(errors)
    if metadata is None:
        for error in errors:
            print(f"  - {error}")
        print("check-architecture: FAILED (could not read the graph)")
        return 1

    packages = {p["name"]: p for p in metadata["packages"]}

    for name in sorted(set(packages) - set(ALLOW)):
        errors.append(
            f"{name}: workspace crate not in the allowlist; classify it in "
            "scripts/check-architecture.py and record the decision (ADR)"
        )
    for name in sorted(set(ALLOW) - set(packages)):
        errors.append(
            f"{name}: in the allowlist but not in the workspace; "
            "remove it from scripts/check-architecture.py"
        )

    for name, package in sorted(packages.items()):
        if name not in ALLOW:
            continue
        actual: dict[str, set[str]] = {"normal": set(), "dev": set(), "build": set()}
        for dep in package["dependencies"]:
            kind = dep.get("kind") or "normal"
            actual.setdefault(kind, set()).add(dep["name"])
            for crate, banned, rule in NAMED_RULES:
                if name == crate and dep["name"] in banned:
                    errors.append(f"{name} -> {dep['name']}: {rule}")
            if dep["name"] == "relora-test" and kind == "normal":
                errors.append(
                    f"{name} -> relora-test: test support must never be a "
                    "runtime dependency (ADR 0005)"
                )
        for kind in ("normal", "dev", "build"):
            allowed = ALLOW[name][kind]
            for dep_name in sorted(actual[kind] - allowed):
                errors.append(
                    f"{name} -> {dep_name} [{kind}]: new dependency edge; "
                    "adding a dependency is ask-first (AGENTS.md) — if "
                    "approved, add it to scripts/check-architecture.py "
                    "with the reason in the PR"
                )
            for dep_name in sorted(allowed - actual[kind]):
                errors.append(
                    f"{name} -> {dep_name} [{kind}]: allowlisted but no "
                    "longer present; remove it from "
                    "scripts/check-architecture.py so the list stays exact"
                )

        expected_features = {k: sorted(v) for k, v in FEATURES[name].items()}
        actual_features = {k: sorted(v) for k, v in package["features"].items()}
        if actual_features != expected_features:
            errors.append(
                f"{name}: feature wiring changed\n"
                f"    expected: {expected_features}\n"
                f"    actual:   {actual_features}\n"
                "    backend features must wire exactly their driver; "
                "if deliberate, update FEATURES in "
                "scripts/check-architecture.py with the reason in the PR"
            )

    if errors:
        print(f"check-architecture: {len(errors)} violation(s)")
        for error in errors:
            print(f"  - {error}")
        return 1
    print(
        f"check-architecture: ok ({len(packages)} crates, dependency "
        "allowlist + feature wiring exact, "
        f"{checked_files} production files within {MAX_LINES} lines)"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

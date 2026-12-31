---
title: Runbook: release
kind: runbook
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Runbook: release

Read when cutting a release. Policy: ADR 0006 (lockstep versioning,
pre-1.0 semver caveat), ADR 0007 (MSRV latest stable).

Publishing uses crates.io Trusted Publishing (OIDC) via
`.github/workflows/release.yml`: pushing a `v*` tag publishes all
eight crates. No long-lived crates.io token exists anywhere; the
workflow exchanges its OIDC token for a short-lived (~30 minute)
registry token. One-time setup, per crate, on crates.io (crate
Settings → Trusted Publishing): owner `ademrdev`, repository
`relora`, workflow filename `release.yml`, environment `release`.
All eight crates must be configured before the first tag-driven
release; a crate added later needs its trusted publisher configured
before the release that first publishes it.

## Preconditions

- `main` is green in CI, including real-Postgres integration tests.
- `CHANGELOG.md` `Unreleased` section describes every user-visible
  change; breaking changes are called out explicitly.
- No open PR is expected to land in this release.
- Every crate being published has its trusted publisher configured
  as above.

## Steps

1. Decide the version. Pre-1.0: breaking changes bump the minor
   version; everything else bumps patch.
2. Bump the version in root `Cargo.toml` only: `[workspace.package]
   version` plus the internal `relora-*` entries in
   `[workspace.dependencies]` (they cannot reference the package
   version, so both live in that one file). Update the README
   status/version mentions and MSRV badge if the toolchain moved.
   In the same change, bump `llms.txt`: its version-matching
   instruction, version strings, raw-GitHub link pins
   (`.../relora/vX.Y.Z/...`, never `main`) and the versioned docs.rs
   link must all move to the new version together — `check-docs`
   fails if the pins do not match `[workspace.package] version`.
   Then run `just gen-llms` so `llms-full.txt` carries the new key
   facts. Each release tag must contain the `llms.txt` describing
   that release.
3. Move `CHANGELOG.md` `Unreleased` entries under the new version with
   today's date; leave an empty `Unreleased` section.
4. Run the full gates from `docs/guides/development.md`, with
   `RELORA_TEST_DATABASE_URL` set so Postgres tests actually run.
5. `cargo package --list` for each crate; confirm READMEs and licences
   are included and no stray files are packaged.
6. Commit as `chore(release): prepare X.Y.Z`, merge through a PR under
   strict branch protection.
7. Tag `vX.Y.Z` on the merge commit and push the tag. That is the
   publish action: `release.yml` verifies the tag matches
   `[workspace.package] version`, authenticates via trusted
   publishing, and publishes all crates in dependency order
   (`relora-core`, `relora-macros`, `relora-migrate`,
   `relora-postgres`, `relora-sqlite`, `relora-test`, `relora-cli`,
   `relora`), waiting for each version to appear on crates.io before
   publishing dependents. Watch the run to completion.
   If the run fails part-way, fix the cause and **re-run the same
   tag's workflow** — it skips versions already on crates.io, so a
   re-run only publishes what is missing. Never re-tag, and never
   publish by hand with a personal token to work around a failure.
8. Verify docs.rs builds for the facade and each crate; check the
   crates.io pages render the intended README, and that the tag's
   `llms.txt` raw links resolve.
9. Rewrite `docs/state/current.md` (release done, next work, gaps).

## Rollback

crates.io versions cannot be unpublished, only yanked. If a published
version is broken: yank it, fix forward with a patch release, and say
so in the changelog. Never re-tag a published version.

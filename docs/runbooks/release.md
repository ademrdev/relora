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

## Preconditions

- `main` is green in CI, including real-Postgres integration tests.
- `CHANGELOG.md` `Unreleased` section describes every user-visible
  change; breaking changes are called out explicitly.
- No open PR is expected to land in this release.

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
   strict branch protection, tag `vX.Y.Z` on the merge commit.
7. Publish all crates together, in dependency order: `relora-core`,
   `relora-macros`, `relora-migrate`, `relora-postgres`,
   `relora-sqlite`, `relora-test`, `relora-cli`, `relora`. Wait for each
   to appear on crates.io before publishing dependents.
8. Verify docs.rs builds for the facade and each crate; check the
   crates.io pages render the intended README.
9. Rewrite `docs/state/current.md` (release done, next work, gaps).

## Rollback

crates.io versions cannot be unpublished, only yanked. If a published
version is broken: yank it, fix forward with a patch release, and say
so in the changelog. Never re-tag a published version.

# Changelog

All notable changes to Relora will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- Audit 3/3 fixes: empty/comment/semicolon-only up files are rejected
  with `Error::EmptyUp` instead of applying as silent no-ops
  (semicolon-only down likewise rejected; `migrate new` template
  warns for both directions); oversized modules split per domain
  (markers/naming/lock/error-debug); macro compile probe test is
  ignored by default and run in a dedicated CI job; lock-timeout
  path no longer emits a misleading unlock warning.
- Audit 2/3 fixes: no-transaction apply records dirty state before
  executing (cancellation/crash cannot leave invisible partial DDL);
  empty/comment-only/near-miss-marker down files are rejected instead
  of reverting as silent no-ops (untouched `migrate new` template
  fails validation with a warning); error `Debug` sanitized like
  Display, with safe table/column/position fields added; `migrations!`
  validates calendar timestamps and slugs at compile time with spanned
  errors and supports absolute paths; advisory-lock cleanup verifies
  backend identity (pid + start time + application-name marker) before
  terminating and guards from session detach; repair of dirty records
  warns in the CLI.
- Audit 1/3 fixes: scaffolded migrations are no longer born
  irreversible; advisory lock cannot leak on error/cancellation
  (detached connection, session termination on drop; `PgBouncer`
  transaction pooling caveat documented); error Display sanitized
  (SQLSTATE/constraint only, never data values); `status`/`validate`
  are read-only; symmetric dirty state for no-transaction apply and
  revert; renamed applied migrations detected; strict timestamp
  version and irreversible-marker validation; repair errors on
  unknown versions and is transactional; `migrations!` compile-time
  embedding macro; CLI per-subcommand flag validation.

### Added

- Phase 1 migrations: `relora-migrate` library (timestamp paired
  up/down SQL files, checksum validation, advisory locking with
  timeout, transactional execution with `no-transaction` opt-out,
  irreversible marker, out-of-order protection, repair with recorded
  reason, embedded and filesystem sources) and `relora-cli`
  (`migrate new/run/revert/status/validate/repair`). Integration
  tests run against real Postgres in CI.

## [0.0.1] - 2026-12-20

### Added

- Phase 0 scaffold: Cargo workspace with `relora`, `relora-core`,
  `relora-macros`, `relora-postgres`, `relora-migrate`, `relora-cli`, and
  `relora-test` crates; CI, license files, and project README.

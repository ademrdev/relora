# Changelog

All notable changes to Relora will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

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

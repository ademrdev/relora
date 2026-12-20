# Changelog

All notable changes to Relora will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Fixed

- Phase 2 audit 3 fixes: `TestDb::truncate` and `cleanup`
  refuse partition/inheritance trees crossing the test-schema
  boundary (`pg_inherits` checked under `ACCESS EXCLUSIVE`
  locks in the same transaction; truncating an internal
  partition/child or a parent with external partitions/children
  no longer deletes rows outside the schema, and cleanup no
  longer drops the internal side of such a tree); cleanup's
  guarantee is documented honestly — existing external
  dependents (including sequence/type/function references, via
  `pg_depend`) are refused and relation-referencing concurrent
  DDL blocks on the locks, but Postgres cannot lock sequences,
  types, or functions, so concurrent DDL newly referencing
  those during cleanup remains a caveat (the README's absolute
  isolation claim is removed); cursor decoding
  caps JSON nesting at 32 levels in the raw scanner, untagging,
  and encoding, so deeply nested forged cursors are
  `InvalidQuery` instead of a stack overflow, and NULL elements
  in array ordering values round-trip via a `null` tag;
  `save()`/upsert with nothing to set (e.g. a primary-key-only
  generated-key model, or an empty upsert update with no managed
  bumps) verify existence with `SELECT ... FOR UPDATE` (or a
  stored-value self-assignment when the conflict value is
  database-generated) instead of self-assigning a generated
  column, which Postgres rejects; derive `known_unsupported`
  recognition is exact-path only (`my::Duration` is a custom
  type, `std::time::Duration` is still rejected) and
  `generated` combined with managed attributes
  (`created_at`/`updated_at`/`soft_delete`/`version`) is a
  derive error; `BPCHAR[]` (reported by sqlx with element type
  `CHAR`), `NAME[]`, and the single-byte `"char"` type (scalar
  and array) decode as text; `in_list` rendering refuses lists
  that would exceed the 60,000 bound-parameter budget with
  `InvalidQuery` instead of a protocol error.
- Phase 2 audit 2 fixes: `Sql` carries provenance
  (`SqlProvenance::Generated` vs `Asserted`) and rollback-mode
  executors (including `RecordingExecutor<Rollback>`) reject
  asserted raw SQL, so `COMMIT` cannot break rollback isolation;
  `Vec<Option<u8>>` is a working `BYTEA[]` (one-byte `BYTEA` /
  NULL elements, `ColumnType::Array(Bytes)`) distinct from
  `Vec<u8>` single `BYTEA`; `TestDb` pools reset session state
  per acquire (`DISCARD ALL` + re-pinned `search_path`, so
  `SET search_path`/`SET ROLE`/temp tables/raw `BEGIN` cannot
  poison the next checkout); truncate drops `CASCADE` and
  cleanup refuses with `Error::ExternalDependents` when objects
  outside the test schema depend on objects inside it (checked
  via `pg_depend` under relation locks) instead of cascading
  outside the schema; sub-millisecond `statement_timeout` rounds
  up to 1ms instead of becoming 0 (disabled); cursor pagination
  rejects ordering by `sensitive` columns (including a sensitive
  primary-key tie-breaker) and `Error::Conflict` redacts a
  sensitive primary key; column constants and `find_by_*`
  methods mirror field visibility; derive type recognition is
  by exact known path (`foo::String`/`foo::Value` are custom
  types, bare `Value` remains JSON), `DateTime<Local>`,
  `Option<Option<T>>`, `text_enum` on `Vec<T>`, and detectably
  unsupported field types are derive errors; NULL
  `TIMESTAMP`/`JSON`/`NUMERIC` are decode errors (type checked
  before NULL); cursors reject duplicate/extra keys and
  misshapen entries; unknown future `Value`/array-element
  variants are `Encode` errors, never bound as NULL; the
  test-database guard only counts pure-ASCII `test` segments
  and reserved schema names (`PUBLIC`, `PG_*`, ...) are rejected
  case-insensitively.
- Phase 2 audit 1 fixes: `TestDb` pools pin `search_path` to the
  isolated schema only (no `public` fallback) and truncate is
  schema-qualified, so same-named `public` tables are invisible
  and untouched; `save()` never resurrects soft-deleted rows and
  never writes `created_at`/`deleted_at` from `self` (trashed
  save is a `Conflict`); `TestDbBuilder`/`relora-test` error
  `Debug` is redacted and identifiers are not echoed; arrays are
  typed (`Value::Array { element, items }`) so empty/all-NULL
  arrays bind as the correct Postgres type and mismatched or
  nested elements are `Encode` errors instead of NULL; the
  `Executor` trait takes `Sql`, obtainable only from generated
  SQL or an `AssertSqlSafe` conversion (bare `&str` never
  executes; `Rollback` exposes no raw/commit path); cursors are
  capped at 4 KiB, bound to table + ordering, type-checked
  against column metadata, and documented as unsigned/readable
  (never order by sensitive columns); naive `TIMESTAMP` and
  plain `JSON` are decode errors (`TIMESTAMPTZ`/`JSONB`
  required); identifiers over 63 bytes are rejected in
  `quote_ident`, the derive, and truncate/schema validation;
  the test-database guard requires a `test` token
  (`latest_production` refused) and `DATABASE_URL` is no longer
  consulted; companion fields mirror field visibility; derive
  validation rejects path attributes, duplicate flags/rename/
  crate, `skip` combinations, `Option` `created_at`/`updated_at`,
  and `unique` on managed fields; nullable unique finders take
  `Option<Inner>` (`None` matches NULL) and `eq(None)` /
  `in_list` with `None` render `IS NULL`; pagination rejects row
  locking; `fetch_one`/`fetch_optional` ignore explicit `limit`;
  new `Error` variants `SerializationFailure`/`Deadlock`/
  `LockTimeout`/`QueryTimeout` with `kind()`/`is_retryable()`;
  `DatabaseOptions` validates all timeouts and gains
  `statement_timeout`; insert/update validate columns against
  metadata; `RecordingExecutor` `Debug` is redacted and records
  attempts (including failures). These are breaking changes to
  the unreleased Phase 2 API (`Value::Array` shape,
  `ColumnMeta::ty`, `ArrayElement::ELEMENT_TYPE`, `Executor`
  taking `Sql`, nullable `find_by_*` signatures,
  `Rollback::transaction` removed, stricter test-DB guard).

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

- Phase 2 testing/integration (2.7–2.8): `relora-test` is now
  implemented — `TestDb` schema-isolated test databases (unique
  schema per test, `search_path` pinned to the schema only via
  `after_connect` (no `public` fallback),
  migrations embedded/from-dir or raw DDL inside the schema,
  cleanup drops the schema) with a non-test-database guard
  (database name must have a `test` token, checked before
  connecting;
  explicit `allow_unsafe()` override), rollback-mode transactions
  (closure and manual wrapper, no commit path), guarded
  truncate-mode (`RESTART IDENTITY`, no `CASCADE`, identifier-validated),
  `Factory` (`build(seq)` / `create` / `create_many`, `Sequence`,
  `unique_suffix`/`unique_email`/`unique_name`), and
  `RecordingExecutor` (SQL-only capture, query-count and
  SQL-contains assertions). CI runs the Phase 2 integration tests
  against a Postgres service with `RELORA_TEST_DATABASE_URL` set
  (explicit step, fails if the variable is missing); README and
  facade docs carry an end-to-end derive/insert/query/transaction
  example; `--no-default-features` builds/tests pass (Postgres
  integration tests and the driver example are feature-gated).

- Phase 2 builder/Active Record/bulk (2.4–2.6): typed `Query<M>`
  builder (filters, ordering, limit/offset, soft-delete scope,
  `FOR UPDATE`/`FOR SHARE`/`SKIP LOCKED`/`NOWAIT` locking,
  `fetch_all`/`fetch_one`/`fetch_optional`/`count`/`exists`,
  value-free `to_sql()`, offset pagination, and keyset cursor
  pagination with mixed-direction expanded predicates and
  unsigned, table-bound cursors (ordering values are readable by
  the holder — do not order by sensitive columns); Active Record CRUD (`insert`/`find`/`find_or_fail`/
  `update`/`save` with optimistic-lock version check, soft/hard
  delete, restore; `find_by_<unique>` now excludes trashed rows);
  `insert_many` (chunked multi-row `RETURNING`, `DEFAULT` cells for
  omitted defaults) and upsert (`insert_on_conflict` with
  `do_nothing`/`do_update`/`do_update_excluded` and the soft-delete
  partial-index predicate); guarded builder `update`/`delete`/
  `force_delete`; escaped `contains`/`starts_with`/`ends_with`
  LIKE helpers. Updates always bump `updated_at = NOW()` and
  `version = version + 1` when declared.
- Phase 2 foundation (2.1–2.3): `#[derive(Model)]` with table/column
  metadata, typed column constants, generated `NewX`/`UpdateX` types,
  `find_by_<unique>` methods, and `#[derive(TextEnum)]` for text
  enums; runtime-agnostic `relora-core` (values, conditions, SQL
  generation primitives, `Executor` trait, single typed sanitized
  error); `relora-postgres` driver (`Database` pool + `Transaction`
  with closure/savepoint/isolation support, raw-SQL `AssertSqlSafe`
  hatch) on sqlx 0.9. `NUMERIC`/`Decimal` support is deferred.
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

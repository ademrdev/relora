# Changelog

All notable changes to Relora will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- Release automation: pushing a `v*` tag now publishes all eight
  crates via crates.io Trusted Publishing (OIDC) from
  `.github/workflows/release.yml`, in dependency order and
  idempotently (already-published versions are skipped on re-run).
  No long-lived crates.io token is stored anywhere. Repository
  infrastructure only; no API or behaviour changes.

## [0.1.2] - 2026-12-31

Housekeeping release: documentation, CI, internal refactors and
tests only. **No API or behaviour changes** from 0.1.1.

### Changed

- Repository documentation organisation: added `AGENTS.md` (contributor
  and AI-agent rulebook) and a standardised `docs/` tree (decision
  records, current state, specs, guides, reference, runbooks), and
  removed internal phase language from the README, crate docs and CI.
  No code or API changes.
- CI hardening: `justfile` mirroring CI (`just check` is the full
  gate), actions pinned by commit SHA, read-only workflow
  permissions, superseded pull-request runs cancelled, and new
  cargo-audit / cargo-machete / typos / docs / architecture gates.
  Removed an unused `tracing` dependency from `relora-cli` found by
  cargo-machete. No API changes.
- Dependency versions centralised in root `[workspace.dependencies]`;
  member crates inherit them. No version, code or API changes.
- Human-first root README (depth moved to `docs/guides/` and
  `docs/reference/`), slim crate-specific READMEs replacing eight
  identical copies, and `llms.txt`/`llms-full.txt` so AI assistants
  can use Relora from a curated index and a generated manual. No
  code or API changes.
- Internal module split: `cursor.rs` and `markers.rs` became
  module directories under the 500-line file limit. Pure move;
  no code, API or behaviour changes.
- Internal module split: the remaining thirteen production files
  over 500 lines were split along their existing seams, and the
  500-line limit is now enforced in CI (`check-architecture`).
  Pure moves; no code, API or behaviour changes.
- Property-based tests (`proptest`, dev-dependency only) for
  cursor round-trip/ordering/tamper handling, `Value`
  conversions, schema-diff convergence and determinism, and
  migration-marker parsing. Tests only; no code, API or
  behaviour changes.
- Benchmarks are now compile-checked in CI weekly and on demand
  (`just check-benches`, all nine detached bench crates,
  `--locked`) so they cannot rot silently; benchmark results in
  `BENCHMARKS.md` remain the dated 2026-12-21 evidence and were
  not re-run. No code or API changes.
- README quickstart now frames its inline table creation
  explicitly as demo-only DDL (real projects use paired
  migrations), and `llms.txt` links are pinned to the release tag
  with a version-matching instruction for AI assistants, enforced
  by the docs gate, so a version's manual cannot silently describe
  a newer API. No code or API changes.

## [0.1.1] - 2026-12-21

### Changed

- Eager-loading (`include`) and model-fetch performance:
  relation loads and model fetches decode rows by column
  index without materializing column-name strings per row,
  Postgres skips the identity decode-coercion pass, and
  relation grouping is index-based over one canonical-key
  map (small FxHash-style hasher with a per-load randomized
  seed, since stored key values can be attacker-influenced;
  see the `key_map::hash` module docs for the bounded
  trade-off). `IN`-list rendering drops its intermediate
  bound-reference vector and reserves its output buffers up
  front (values are still cloned once into the parameter
  list, as before; relation keys are now moved into the
  `IN` condition rather than cloned there first), and the
  Postgres prepared-statement cache-key signature
  run-length encodes repeated parameter types instead of
  spelling out every one. No supported-API or semantics
  changes: the plumbing this adds is hidden — a defaulted
  `#[doc(hidden)]` `Executor::fetch_values` hook (custom
  `Executor` implementations keep working unchanged and
  need not implement it), a `#[doc(hidden)]` coercion
  helper, and the hidden erased-executor trait now fetching
  values instead of raw rows. Code that named that hidden
  plumbing directly will need updating; it was never
  supported API.
- Repository/community polish: README overhaul with comparison and
  quickstarts, CONTRIBUTING/SECURITY/SUPPORT/Code of Conduct, issue
  and PR templates, Dependabot, CodeQL, runnable SQLite example.
  (Documentation; crates.io READMEs updated in this release.)
- Benchmarks: `BENCHMARKS.md` with reproducible harness and raw
  data comparing Relora, SeaORM, Diesel, and raw sqlx.
- Dependencies updated: `syn` 3, `sha2` 0.11, `actions/checkout` 7.

## [0.1.0] - 2026-12-21

### Added

- SQLite backend (Phase 5): SQL generation in `relora-core`
  is parameterized by a new public `Dialect` (Postgres
  default, rendering unchanged; SQLite placeholders, `ILIKE`
  lowering, NULL ordering, offset-without-limit, client-stamped
  `updated_at`, storage-class decode coercion, explicit error
  for user-requested row locking). New `relora-sqlite` crate:
  `Database`/`Transaction` mirroring the Postgres API
  (`TxMode::Immediate` as the row-locking substitute),
  `RETURNING` and `ON CONFLICT` upsert, WAL + `busy_timeout`
  options, `foreign_keys`/`case_sensitive_like` always on,
  type mapping documented in the crate docs (fixed-width
  RFC 3339 UTC text timestamps, text UUID/JSON, integer bool,
  blob bytes; arrays unsupported). Facade feature `sqlite`
  is additive; Postgres remains the default.
- SQLite migrations: `Migrator::run_sqlite` / `revert_sqlite`
  / `status_sqlite` / `validate_sqlite` / `repair_sqlite`
  with the same tracking table, checksums, and strict
  validation as Postgres; serialization via `BEGIN IMMEDIATE`
  plus a savepoint per migration instead of an advisory lock;
  `no-transaction` migrations pre-record dirty state.
  `relora migrate` accepts SQLite URLs (`sqlite:app.db` or a
  bare `.db` path); `relora check` remains Postgres-only and
  says so. `relora_test::SqliteTestDb` provides in-memory /
  temp-file / guarded-path isolation with DDL or migrations,
  rollback/truncate, and recording.
- MySQL evaluated and deferred (no implementation): no
  `RETURNING`, non-column-targeted upsert conflicts, no
  partial unique indexes, non-transactional DDL migrations.
  See README Backends.
- Backend feature gating: `relora-migrate`, `relora-test`,
  and `relora-cli` gained `postgres`/`sqlite` features (both
  on by default); the facade forwards its backend features to
  `relora-migrate`. A SQLite-only build
  (`--no-default-features --features sqlite`) now compiles no
  Postgres driver or TLS stack in any crate, and vice versa.
  `relora check` in a build without the `postgres` feature
  reports that instead of failing to connect.

### Fixed

- Phase 5 audit fixes. SQLite URL parameters are honored
  (`mode=ro`/`rw` never create the file, `mode=rwc` creates,
  contradictory options are `InvalidConfig`, private-cache
  in-memory URLs are rejected because pooled connections
  would see different databases); new
  `Database::connect_path` for literal file names and
  `Database::from_pool_verified` for foreign pools. Pooled
  SQLite connections are reset on release/acquire (open
  transaction rolled back, attachments detached, temp
  objects dropped, pragmas restored). `insert_many` is
  atomic across heterogeneous column-set runs on both
  backends (new defaulted `Executor::fetch_rows_atomic` hook;
  custom executors that do not override it keep sequential,
  non-atomic behavior). Binding `NaN` on SQLite is an
  `Encode` error instead of silently storing `NULL`.
  Relation key grouping follows each dialect's comparison
  (SQLite keeps nanosecond timestamps, bool/integer and
  text-spelling canonicalization). `SqliteTestDb` reserves
  its file with `O_EXCL`, never follows a planted symlink or
  sidecar, cleans up after setup failure, and deletes only
  the exact file it created. The SQLite migrator rejects
  transaction-control statements before executing anything,
  maps no-transaction bookkeeping failures to
  `DirtyRecordFailed` and lock re-acquire contention to
  `LockTimeout`, and gained
  `MigratorOptions::sqlite_disable_foreign_keys` for
  table-rebuild migrations (verified with
  `foreign_key_check`); adding that field breaks exhaustive
  `MigratorOptions` struct literals — use
  `..MigratorOptions::default()`. Pool/busy/lock timeouts are
  bounded at 24 hours (`InvalidConfig`/`InvalidOptions`).
  `relora migrate status`/`validate` are read-only on SQLite
  (no file creation, no WAL conversion) and URL routing
  handles query strings and uppercase schemes.
  `Error::LockTimeout`'s display is dialect-neutral.
- Phase 5 audit-2 fixes. The SQLite migrator's
  transaction-control scan uses SQLite's non-nesting block
  comments (`/* /* */ COMMIT;` is caught), rejects
  session-pragma assignments in migrations
  (`Error::SessionPragma`), and resets session state
  (pragmas, attachments, temp objects) before the run and
  after every migration. Every `:memory:` URL spelling
  (`file::memory:`, percent-encoded forms and parameter
  values) is recognized as shared-cache in-memory with a
  keepalive, and `cache=private` is rejected in all of
  them; duplicate/contradictory `immutable`/`mode`
  parameters are `InvalidConfig`, and
  `Database::connect_path(":memory:")` is rejected instead
  of silently opening an in-memory database. Pool reset
  restores a configured `busy_timeout` of zero, the
  `locking_mode`/`trusted_schema`/
  `reverse_unordered_selects`/`recursive_triggers`
  pragmas, temp objects named like `sqliteXshadow`, and
  the configured journal mode in both directions
  (`wal = false` enforces DELETE). `insert_many` decodes
  `RETURNING` rows and validates their count inside the
  atomic boundary (`Executor::fetch_rows_atomic` gained a
  validator parameter — custom implementations must run it
  before committing), so trigger-skipped rows
  (`RAISE(IGNORE)` / `RETURN NULL`) and decode failures
  roll back. `SqliteTestDb` reserves and identity-checks
  its `-wal`/`-shm` sidecars (a planted sidecar is never
  deleted, sidecar symlinks are refused even under
  `allow_unsafe`), and its truncate resets AUTOINCREMENT
  sequences case-insensitively. A SQLite-only `relora-cli`
  build's dev graph no longer pulls the Postgres driver.
- Phase 5 audit-3 fixes. A percent-encoded `?` inside a
  `file:` SQLite filename (`file:app.db%3Fmode%3Drwc`,
  `file::memory:%3Fcache%3Dprivate`, any embedded URI
  parameter) is `InvalidConfig` instead of embedding
  parameters SQLite honored over the declared mode/cache
  and the CLI's forced read-only connect. Pool reset now
  restores the full migrator session-pragma baseline
  (`count_changes`, `legacy_alter_table`, `temp_store`,
  `cache_size`, `mmap_size`, `automatic_index`, column-name
  pragmas, `analysis_limit`, `cell_size_check`,
  `wal_autocheckpoint`, `journal_size_limit`,
  `checkpoint_fullsync`), and the migrator reset gained
  `checkpoint_fullsync`. `SqliteTestDb` reserves/vets and
  identity-checks the `-journal` sidecar alongside
  `-wal`/`-shm`; sidecars absent at setup beside an
  existing file are reserved so a swapped-in sidecar is
  preserved by cleanup, never deleted through SQLite's
  close. Migration SQL scanning covers
  `CREATE TRIGGER IF NOT EXISTS` bodies, and
  `has_executable_sql` treats block comments as
  non-nesting, matching SQLite and the
  transaction-control scanner.
- Phase 5 audit-4 fixes. The session-pragma set is
  complete: pool reset and the migrator's session reset
  restore `read_uncommitted`, `secure_delete`,
  `cache_spill`, `max_page_count`, `threads`,
  `soft_heap_limit`, and `legacy_file_format` to their
  baselines, and migrations setting any of them are
  rejected pre-execution (`Error::SessionPragma`). A
  `?vfs=` SQLite URL parameter is `InvalidConfig`
  instead of being handed to SQLite (`vfs=unix-none`
  disables locking). Migration SQL scanning no longer
  splits statements on a `;` inside a quoted identifier,
  and the CLI recognizes percent-encoded in-memory
  SQLite URLs in routing and its read-only commands.
- Phase 5 audit-5 fixes. The session-pragma set was
  re-audited against the bundled SQLite's full
  `PRAGMA pragma_list`: `checkpoint_fullsync` was a
  misspelling of `checkpoint_fullfsync` (unknown pragmas
  are silently ignored, so the scan and resets never
  covered it), and `fullfsync`,
  `empty_result_callbacks`, `default_cache_size` (the
  persistent header cookie is cleared when non-pristine,
  not just the session `cache_size`), `auto_vacuum` /
  `page_size` / `encoding`, `temp_store_directory` /
  `data_store_directory` / `lock_proxy_file`, and
  `schema_version` are now rejected in migrations and
  reset by the pool/migrator baselines where a reset can
  undo them. `hard_heap_limit` is rejected in migrations
  only: it is process-global and the pragma can only
  lower it, so no reset can undo raw SQL setting it
  (likewise `schema_version`'s persistent cookie).
  The two `postgres_crud` integration tests, which share
  one table through drop-and-recreate setup, are
  serialized on a lock instead of racing in parallel.
- Phase 5 audit-6 fixes. The migrator's session-pragma
  scan strips an `EXPLAIN` / `EXPLAIN QUERY PLAN` prefix
  and UTF-8 BOMs before scanning: SQLite applies a
  pragma assignment while preparing an `EXPLAIN` and
  skips a BOM before a statement, so
  `EXPLAIN PRAGMA hard_heap_limit = ...` and
  BOM-prefixed `PRAGMA ...` previously bypassed
  rejection (the former lowers a process-global limit
  no reset can undo). The marker and executable-SQL
  scanners likewise treat a BOM as whitespace, so a
  BOM-saved file's `relora:no-transaction` /
  `relora:irreversible` markers are recognised and
  BOM-only SQL is empty, not a silent no-op. Pool and
  migrator reset batches now also set
  `activate_extensions = OFF` (it was in the rejection
  set but missing from both batches).
- Phase 5 audit-7 fixes. The SQLite migrator's
  session-pragma scan recognizes a single-quoted pragma
  name/schema (`PRAGMA 'foreign_keys' = OFF`,
  `PRAGMA main.'foreign_keys' = OFF`,
  `PRAGMA 'main'.foreign_keys = OFF`), which SQLite
  executes but the scan previously blanked as an ordinary
  string literal; those spellings — including under
  `EXPLAIN` / `EXPLAIN QUERY PLAN` and after a BOM — are
  now rejected pre-execution (`Error::SessionPragma`).
  Single-quoted pragma reads, persistent header pragmas
  (`user_version`, `application_id`), and ordinary string
  literals holding pragma text remain allowed.
- Phase 5 audit-8 fixes. The migrator's session reset
  clears `temp_store_directory`, `data_store_directory`,
  and `lock_proxy_file` only outside a transaction (entry
  and `no-transaction` resets): `temp_store_directory` is
  process-global, so a second connection setting it
  mid-run made the per-migration in-transaction clear
  fail ("temporary storage cannot be changed from within
  a transaction") and intermittently failed an
  otherwise-applied migration. A mid-run set is now
  deferred to the next outside-transaction reset instead
  of being cleared — or failed on — inside the run's
  transaction. The `relora-sqlite` pool reset is
  unchanged: it always runs outside a transaction, where
  the clear is legal.
- Phase 5 audit-9 fixes. Every SQLite migrator entry
  point first rolls back, best-effort, any transaction
  raw SQL left open on the pooled connection: inside such
  a transaction the locked paths' entry reset was not
  actually outside a transaction (`foreign_keys` silently
  no-oped, clearing `temp_store_directory` could fail,
  `synchronous` could not change) and `BEGIN IMMEDIATE`
  could not start, while `status_sqlite` reported the
  uncommitted phantom tracking state as applied.
  Tracking-table reads are `main.`-qualified, so a temp
  shadow of `_relora_migrations` cannot fake applied
  state either. `status_sqlite` still neither detaches
  nor session-resets, so it stays usable on a read-only
  or single-connection in-memory pool.
- Phase 5 audit-10 fixes. `run_sqlite` / `revert_sqlite`
  / `repair_sqlite` on a bare in-memory pool (no
  `relora-sqlite` keepalive outside the pool) no longer
  destroy the database they just migrated: the locked
  paths detach their connection and close it afterwards,
  and a shared-cache in-memory database is dropped when
  its last connection closes. Entry now detects an
  in-memory (or temporary) `main` database and holds a
  second pooled connection open as a keepalive for the
  whole locked run when the pool permits; a
  `max_connections = 1` pool cannot spare one, so the run
  is refused before anything applies with the new
  `Error::InMemoryPoolTooSmall`, leaving the database
  untouched (raise `max_connections` to at least 2, or
  use a file database; `status_sqlite` is unaffected).
  A `cache=private` in-memory pool remains unsupported
  for pooled migrations, as each connection sees a
  different database. Also corrected the
  `Database::connect_path` documentation: an empty path
  and `":memory:"` are rejected (they never delegated to
  the in-memory form), as are non-UTF8 paths.
- Phase 5 audit-11 fixes. Shared-cache in-memory lock
  contention (`SQLITE_LOCKED`, which bypasses
  `busy_timeout`) is now waited out until the configured
  timeout everywhere instead of failing instantly with a
  cryptic error or hanging: migrator entry (pool
  acquires, in-memory detection, keepalive acquire,
  entry reset + `BEGIN IMMEDIATE`), `status_sqlite`,
  lock re-acquires, tracking reads/writes, commits, and
  transactional migrations (retried inside their
  savepoint) are deadline-bound by `lock_timeout` and
  surface `Error::LockTimeout`; concurrent migrators
  serialize or time out cleanly. `relora-sqlite`
  statements, transaction begins, stream first rows,
  and the pool reset gate likewise retry until
  `busy_timeout` (the reset previously discarded and
  reopened connections until the acquire timeout, and
  a deferred reset can no longer leak a poisoned
  connection into user SQL). A poisoned idle connection
  holding the lock is rolled back whichever entry role
  reuses it. `cache=private` in-memory pools are now
  detected at migrator entry and refused before
  applying anything with the new
  `Error::InMemoryPrivateCache`; keepalive acquire
  failures name the remedy (raise `max_connections` or
  release pooled connections) and are bounded by
  `lock_timeout`.
- Phase 5 audit-12 fixes. SQLite migrator entry and
  `status_sqlite` now drain *all* idle pooled
  connections on lock contention (`try_acquire` until
  none are left), roll back any transaction raw SQL
  left open on each, and hold them until entry (or the
  status read) completes: draining only one idle
  connection left a poisoned connection hiding behind
  clean idle ones holding the schema lock, so entry
  timed out on its own pool. Checked-out connections
  are still never touched — a concurrent migrator
  holding the lock is waited out. Entry session-reset
  contention (the header-writing read-back pragmas)
  is likewise waited out until `lock_timeout` instead
  of returning an instant `LockTimeout` when
  concurrent migrators race entry. The concurrent-
  migrators test synchronizes on the lock actually
  being held (probe-observed) and asserts applied
  counts as the set {0, 1} in both legs, and CI runs
  the `sqlite_lock` / `lock_contention` suites as
  explicit targets.

- Relation declarations (Phase 3 task 3.1, metadata only):
  `#[relora(has_many(name = "posts", target = Post,
  foreign_key = "author_id"))]` on the struct (likewise
  `has_one` / `belongs_to`; never relation fields). `name`
  defaults to the `snake_case` target name (pluralized for
  `has_many`), `foreign_key` is required and explicit, and
  `local_key` defaults to the primary-key column of the table
  it lives on; keys are database column names. Each
  declaration generates a typed descriptor constant
  (`User::POSTS: Relation<User, Post, UserPosts>`, with a
  generated marker type) and a `Model::RELATIONS` entry
  (`RelationMeta` / `RelationKind` in `relora-core`,
  re-exported by the facade), and the target-side key column
  is const-asserted against the target model's metadata.
- Relation loading (Phase 3 task 3.2): lazy accessor methods
  (`user.posts(&db).await` -> `Vec<Loaded<Post>>`,
  `post.author(&db).await` -> `Option<Loaded<User>>`; null
  foreign keys run no query) and `include` eager loading
  (`User::query().include(User::POSTS).fetch_all(&db)` ->
  `Vec<Loaded<User, (UserPosts,)>>`). Loading is batched —
  one `IN` query per relation for the whole parent set, none
  for an empty parent set or all-null keys — soft-deleted
  targets are excluded, rows are ordered by target primary
  key, and a to-one relation matching multiple rows is
  `Error::MultipleRows`. The include set is recorded in the type (typed slot storage), so
  calling an accessor that was not included is a compile
  error; accessors come from generated traits
  (`UserPostsRelation`) generated next to the model, imported
  at call sites in other modules. Up to eight relations per
  level; per-relation ordering/limits/filters, relation
  counts, and including soft-deleted targets are deferred
  (ordering is target primary key ascending).
- Nested includes (Phase 3 task 3.3):
  `include(User::POSTS.then(Post::COMMENTS))` eager-loads
  relations of the target rows, batched per level (one `IN`
  query per relation in the tree, never N+1 at any depth; an
  empty intermediate level runs no deeper query). Sibling
  nested relations chain with `.and(..)`, deeper levels nest
  in the argument (`POSTS.then(COMMENTS.then(AUTHOR))`), and
  the marker records the nested set in the type
  (`UserPosts<(PostComments,)>`, so `user.posts()` yields
  `&[Loaded<Post, (PostComments,)>]` and a non-included nested
  accessor is a compile error). Soft-deleted rows are excluded
  and primary-key order holds at every level, to-one
  multiplicity is `Error::MultipleRows` at any level (checked
  before descending), and self-relations/cycles load exactly
  the depth the spec's type fixes. Including the same relation
  twice at one level (plain, nested, or both) is unsupported —
  its accessor is ambiguous (compile error) and fetching
  returns `Error::InvalidQuery` before any query runs (parent
  query included, even with no matching parents); merge with
  `.and(..)`. At most eight relations per level
  (depth unbounded by the library); per-relation
  ordering/limits/filters, relation counts, and including
  soft-deleted targets remain deferred.
- Phase 3 integration/docs (task 3.4): README and facade docs
  carry relations/`include`/nested-include and jiff examples
  and the deferred-items list; CI's Postgres integration step
  is named for Phase 2+3 and runs the relation/`include`
  integration tests (`postgres_include`) against the Postgres
  service, failing loudly if `RELORA_TEST_DATABASE_URL` is
  missing (the tests otherwise skip silently).
- Transaction polish (Phase 4 task 4.1):
  `Database::transaction_retry` /
  `transaction_with_retry` retry the whole transaction only
  on serialization failure (40001) or deadlock (40P01),
  including at `COMMIT`, with bounded attempts
  (`RetryOptions`, default 5 total, hard cap 100) and
  exponential backoff with equal jitter; no other error
  retries, and the `AsyncFnMut` closure must be re-runnable
  (re-read state per attempt, side effects idempotent or
  deferred). `TxOptions::statement_timeout` sets a
  per-transaction `SET LOCAL statement_timeout` overriding
  the pool-level timeout for that transaction only (zero
  rejected, sub-millisecond rounds up to 1ms, expiry is
  `Error::QueryTimeout`). Cancellation semantics documented
  and integration-tested: dropping/aborting rolls back and
  never commits partial work, but mid-statement cancellation
  does not interrupt the statement server-side (no cancel
  request; the pooled connection stays busy until it
  finishes — use `statement_timeout`), and cancellation
  racing `COMMIT` may still have committed.
- Typed aggregates (Phase 4 task 4.2): `count_column`,
  `count_distinct`, `sum`, `avg`, `min`, `max` terminals and
  aggregate expressions from column constants
  (`Order::TOTAL.sum()`, `count()`), plus `group_by` with
  `HAVING` comparisons, key/value ordering, and
  limit/offset. Filters and soft-delete scope match row
  fetches; empty input counts `0` and sums/averages/extremes
  `None`. Postgres-honest result types (`i32` sum
  `Option<i64>`, `i64` sum exact `Option<i128>`, float
  sum/avg `Option<f64>`; `avg` documented as an `f64`
  approximation); summing a non-numeric column is a compile
  error. Multi-column `GROUP BY`, grouping sets/rollup/cube,
  and multiple aggregates per grouped query are deferred.
- Typed joins (Phase 4 task 4.3): `inner_join` / `left_join`
  through a declared relation descriptor and
  `inner_join_on` / `left_join_on` through an explicit typed
  column equality (`Column::eq_column`; mismatched types and
  wrong-direction relations are compile errors), fetching
  `(M, N)` / `(M, Option<N>)` pairs. Per-side typed filters,
  ordering, and soft-delete scopes; `match_filter_right` and
  the right scope render in `ON` (unmatched left rows survive
  as `None`), `filter_right` renders in `WHERE` (eliminates
  unmatched left rows, as in SQL). Self-joins via `t0`/`t1`
  aliasing; null keys never match; `has_one` cardinality is
  not enforced (SQL pair semantics). One join per query;
  chaining joins, join+`include`, and aggregating joined
  pairs are deferred.
- Schema-drift checking (Phase 4 task 4.4): `SchemaManifest`
  built from model metadata (`SchemaManifest::builder()
  .model::<User>().build()`, JSON via `to_json`/`from_json`),
  `relora check --manifest <path> [--schema <name>]
  [--format text|json]` in the CLI, and `check_schema` /
  `introspect_schema` in `relora-postgres` (re-exported by the
  facade). Exit codes `0` no error-severity drift, `1` drift,
  `2` check failed; the schema is explicit (`search_path` not
  consulted). Approximate by design: tables/columns/
  nullability/primary keys/single-column uniqueness/mapped
  types are checked (`TIMESTAMPTZ`/`JSONB` only); lengths,
  defaults, check constraints, foreign keys,
  non-unique/composite-unique indexes, and views are not.
- Streaming fetch (Phase 4 task 4.5):
  `User::query().fetch_stream(&db)` returns
  `Result<ModelStream<'_, User>>` — a boxed
  `Stream<Item = Result<User>>` (futures-core, re-exported as
  `relora::Stream`) yielding rows one at a time with bounded
  memory instead of collecting a `Vec`. Filters, soft-delete
  scope, ordering, limit/offset, and row locking behave as in
  `fetch_all`; invalid queries fail eagerly, execution/decode
  failures arrive as one terminal `Err` item after the good
  rows. Works on `Database` and `Transaction` (plus
  `raw_fetch_stream` on both): a producer task owns the
  connection and forwards decoded rows through a bounded
  (16-row) channel, so delivery is poll-driven with
  backpressure; nothing executes until first poll, and early
  drop releases the pooled/transaction connection (the
  in-flight statement is not cancelled server-side — see
  `Query::fetch_stream` docs). `Executor::stream_models` is
  the new trait method, with a buffered default over
  `fetch_models` so custom executors keep working;
  `OwnedSql` is its owned-SQL input. Join and
  aggregate/grouped streaming are deferred.

- Phase 4 integration/docs (task 4.6): facade crate docs
  split into domain guide modules (`guides::relations`,
  `guides::aggregates`, `guides::joins`,
  `guides::schema_check`; documentation-only, API and
  doctests preserved) so `crates/relora/src/lib.rs` is back
  under the 500-line standard; README status/features cover
  Phase 4 with a consolidated deferred list; CI's Postgres
  integration step is named for Phase 2+3+4 and explicitly
  runs the new Phase 4 integration targets (transaction
  retry/timeout/cancellation, aggregates, joins, schema
  check incl. CLI, streaming) against the Postgres service,
  failing loudly if `RELORA_TEST_DATABASE_URL` is missing.

### Changed

- Date/time types switched from chrono to
  [jiff](https://docs.rs/jiff) before first publish (chrono is
  unmaintained, RUSTSEC-2026-0543; the `deny.toml` ignore is
  removed and chrono is no longer a dependency anywhere):
  `DateTime<Utc>` becomes `jiff::Timestamp` (`TIMESTAMPTZ`,
  including `created_at`/`updated_at`/soft-delete fields),
  `NaiveDate` becomes `jiff::civil::Date` (`DATE`), and
  `NaiveTime` becomes `jiff::civil::Time` (`TIME`). jiff is
  re-exported as `relora::jiff` / `relora_core::jiff`. The
  derive recognizes bare `Timestamp`/`Date`/`Time`, the
  `jiff::`/`civil::` paths, and the Relora re-export paths;
  civil `DateTime`, zoned datetimes, and the legacy naive type
  names are derive errors pointing at the jiff replacement.
  sqlx 0.9 has no jiff support, so `relora-postgres` carries a
  thin conversion layer (Postgres binary formats): Postgres
  microsecond precision floors sub-microsecond nanoseconds on
  bind, and `infinity`/`-infinity` timestamps and dates,
  out-of-jiff-range values, and `24:00:00` times are decode
  errors instead of clamped/wrapped values. Keyset cursors
  keep the same text forms, so cursors issued before the switch
  still decode.

### Fixed

- Phase 4 audit 2 fixes: *caught* mid-statement
  cancellation inside a transaction (client timeout /
  `select!` loss, then closure `Ok`) no longer silently
  rolls back while reporting success — an in-flight guard
  armed on first poll records an unknown abort on drop
  across executor, savepoint, internal-statement, and
  stream-producer paths, commit rolls back with the new
  distinguishable `Error::UnknownOutcome` (not
  auto-retryable; a known error drained afterwards, e.g.
  from a stream, replaces it and keeps its retryability),
  a statement cancelled inside a savepoint recovers the
  outer transaction, and cancelling the savepoint future
  itself poisons the transaction; transaction streams
  drain on every exit (terminal decode/database error,
  consumer drop, failed send) and record the drained
  error, and producer death records an unknown abort;
  schema-check type mapping requires the resolved type
  and array element type to live in `pg_catalog`, so a
  user type shadowing a builtin (`app."int8"`) never
  checks as the builtin. Also: manifest validation/diff
  are hash-indexed (linear), duplicate manifest JSON keys
  and control characters in manifest names are rejected
  (report text escapes database-side control characters),
  CLI parse errors never echo argv values and broken
  pipes exit gracefully instead of panicking,
  `RetryOptions` backoff is capped at 60s
  (`MAX_RETRY_BACKOFF`), and oversized files split by
  domain (`postgres_joins` checks, `relora-test` test-db
  rollback/guard/teardown, transaction raw methods).
- Phase 4 audit 1 fixes: a statement error caught inside a
  transaction no longer silently rolls back while reporting
  success — the transaction records its first aborting
  error, `commit`/closure-`Ok` returns it (caught
  40001/40P01 still retries), and `savepoint` recovers the
  outer transaction; grouped `order_by_value` over an `i64`
  sum orders numerically instead of lexicographically over
  the `::TEXT` decode alias; left-join presence is decoded
  from an explicit marker column (a matched row with a NULL
  primary key is a decode error, not `None`); schema check
  resolves domains recursively with domain `NOT NULL`/
  defaults, `diff_schema`/`schema_manifest` validate the
  manifest (both now return `Result`), insert-breaking
  extra/default/generated drift is error-severity, and
  manifest JSON is capped at 16 MiB; stream producers
  observe consumer drop while waiting for a connection and
  producer death yields a terminal error instead of a clean
  end; CLI args `Debug` redacts the database URL, tracing
  goes to stderr, duplicate flags error, and `--help` works
  after subcommands; join `count`/`exists` validate
  limit/offset; recording executor records streams on first
  poll. Oversized Phase 4 files split by domain with no API
  change.
- Phase 3 audit 1 fixes: the include-set traits (`Includes`,
  `AppendInclude`, `IncludeSet`) are sealed and relation
  descriptors/metadata are derive-only (no public
  constructors), with typed slot storage checked at assembly
  and descriptor metadata validated against its marker and
  the declared relations before any query — a forged
  descriptor/marker pairing errors instead of returning wrong
  rows or an empty accessor. Relation key grouping
  canonicalizes keys as Postgres compares them (int↔float
  including float-target conversion, microsecond-floored
  `TIMESTAMPTZ`/`TIME`, deep JSONB numeric equivalence, NaN
  float arrays) with hash-based deduplication/grouping, and a
  fetched row matching no parent is an error, never dropped.
  Relation names `table`/`relations` (and fields whose column
  constant would be `TABLE`/`RELATIONS`) are rejected, since
  they would shadow `Model::TABLE` / `Model::RELATIONS`.
  Duplicate includes are rejected before any query, even with
  empty parents. Temporal encode range is pre-validated
  (pre-4713 BC jiff values are clear encode errors) and
  temporal decode errors preserve their sanitized detail.
  The facade re-exports the include-set traits.
- Phase 3 audit 2 fixes: relation key canonicalization now
  takes both declared key types and mirrors Postgres's
  float-against-integer comparison in `float8` — integer keys
  no longer convert to `f32` against a `FLOAT4` target (an
  `i32`/`i64` key of 16777217 no longer merges with 16777216,
  which dropped or misassigned rows depending on parent
  order), and a float parent key against an integer target
  groups exactly as Postgres matched it. Prepared statements
  carry a parameter-type signature comment so the same SQL
  bound with different parameter types (i64 then i32) no
  longer collides in sqlx's SQL-only statement cache
  (SQLSTATE `08P01`). Documented limits: text relation keys
  group by exact string (`BPCHAR` trailing-space and
  nondeterministic-collation equality surface as the
  unmatched-row error), JSONB numbers beyond
  `serde_json::Number`'s `i64`/`u64`/`f64` round to `f64`,
  and jiff's actual `Timestamp::MIN`/`MAX` bounds. Error
  messages no longer contain runs of spaces from collapsed
  line continuations.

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

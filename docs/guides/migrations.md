---
title: Migrations and the CLI
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Migrations and the CLI

Schema is owned by SQL migration files you write. Relora never
generates migrations from model diffs and never syncs schema from
structs; migrations are explicit, paired, checksum-validated and
lock-protected.

## CLI

Install the CLI with `cargo install relora-cli --version 0.1.1`, then:

```sh
relora migrate new create_users        # paired .up.sql / .down.sql
relora migrate run   --database-url "$DATABASE_URL"
relora migrate status                  # applied and pending (read-only)
relora migrate revert --steps 1
relora migrate validate                # applied state vs files (read-only)
relora migrate repair --reason "..."   # repair checksum mismatches
relora check --manifest schema-manifest.json   # schema-drift check (Postgres)
```

Options: `--dir <path>` (migrations directory, default
`./migrations`), `--database-url <url>` (Postgres or SQLite URL,
`sqlite:...` for SQLite; default `$DATABASE_URL`),
`--allow-out-of-order`, `--steps <n>` (revert, default 1),
`--reason <text>` and `--version <version>` (repair). `relora check`
takes `--manifest <path>` (required), `--schema <name>` (default
`public`; `search_path` is not consulted) and `--format text|json`;
exit codes are 0 = no error-severity drift, 1 = drift found,
2 = the check itself failed.

## Rules

- Migrations are timestamp-versioned paired `.up.sql` / `.down.sql`
  files. Down migrations are required, or the migration carries an
  explicit `-- relora:irreversible <reason>` marker.
- Applied migrations are checksum-validated; execution is
  transactional and lock-protected (advisory lock on Postgres,
  `BEGIN IMMEDIATE` write lock plus a savepoint per migration on
  SQLite). Out-of-order or missing applied migrations are hard
  errors unless `--allow-out-of-order` is passed deliberately.
- Migrations are never auto-applied on startup. Run them explicitly
  from the CLI, your deployment step, or the `Migrator` API.
- On SQLite, `migrate status`/`validate` open the database read-only
  — they never create the file or convert its journal mode.
  Table-rebuild migrations that other tables reference need
  `MigratorOptions::sqlite_disable_foreign_keys`;
  transaction-control statements (`COMMIT`, `BEGIN`, …) inside a
  SQLite migration are rejected before anything executes.

## Embed migrations in your binary

```rust
// Fragment: embed paired files at compile time.
let migrator = relora::migrate::Migrator::embedded(
    relora::migrations!("./migrations"),
)?;
```

The path is relative to the invoking crate's manifest directory.
Files are paired and validated at compile time and embedded with
`include_str!`, so editing a migration triggers a rebuild; adding a
brand-new file may require touching a Rust source file for Cargo to
re-run the macro. Alternatively load them from a directory with the
`Migrator` API at runtime. See docs.rs for `relora-migrate` for the
full API.

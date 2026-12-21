# relora-sqlite

SQLite driver for [Relora](https://github.com/ademrdev/relora), built on
sqlx with a bundled SQLite. It implements Relora's `Executor` for
`Database` (pooled) and `Transaction`, so the same models, typed query
builder, Active Record, relations, and bulk operations that run on
Postgres run on SQLite — with SQLite's real semantics, documented where
they differ (type affinity and storage classes, text-stored
UUID/JSON/temporal values, database-wide write locking instead of row
locks, integer `SUM` overflow errors, and no `RETURNING`-based
streaming differences hidden from you).

> **Status: early development.** Do not use in production yet.

## Example

```rust
use relora_sqlite::Database;

async fn run() -> Result<(), Box<dyn std::error::Error>> {
    // Creates the file if missing; WAL journaling,
    // `foreign_keys = ON`, and case-sensitive `LIKE` by default.
    let db = Database::connect("sqlite:app.db").await?;
    db.close().await;
    Ok(())
}
```

URL parameters are honored: `sqlite:app.db?mode=ro` opens read-only
and fails if the file is missing instead of creating it,
`mode=rwc` creates, and `mode=memory` (or `sqlite::memory:`) is an
in-memory database. Options that contradict the URL mode are an
`InvalidConfig` error rather than silently overriding it. For a
filesystem path, prefer `Database::connect_path`, which never
interprets `?` or `#` in the file name.

Pooled connections are reset on release/acquire — open transactions
rolled back, attached databases detached, temp objects dropped, and
the driver's pragmas restored — so raw SQL on a pooled connection
cannot leak session state to the next checkout.

Most users should depend on the `relora` facade crate with the
`sqlite` feature instead of this crate directly:

```toml
relora = { version = "0.0.1", default-features = false, features = ["sqlite"] }
```

A SQLite-only build compiles no Postgres driver or TLS stack.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE)
or [MIT license](LICENSE-MIT) at your option.

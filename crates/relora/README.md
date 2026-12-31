# Relora

The facade crate and the normal entry point: `#[derive(Model)]`, the typed query builder, Active Record CRUD, relations with batched `include`, migrations, and backend features (`postgres` by default, `sqlite` additive). Most users should depend on this crate only.

```toml
[dependencies]
relora = "0.1"  # Postgres; add features = ["sqlite"] for SQLite
```

Part of [Relora](https://github.com/ademrdev/relora), an async-first
Rust ORM for Postgres and SQLite (0.1.1, early development). All
crates version and publish in lockstep.

- API reference: <https://docs.rs/relora>
- Guides and project README: <https://github.com/ademrdev/relora>
- AI assistants: <https://raw.githubusercontent.com/ademrdev/relora/main/llms.txt>

## License

Dual-licensed under MIT or Apache-2.0, at your option.

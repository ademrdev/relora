# relora-core

Core model metadata, values, conditions, SQL generation, dialect abstraction, the `Executor` boundary and the typed sanitised `Error`. Depends on neither Tokio nor sqlx. Depend on this directly only when building a backend or tooling against the core traits; applications should use the `relora` facade.

Part of [Relora](https://github.com/ademrdev/relora), an async-first
Rust ORM for Postgres and SQLite (0.1.2, early development). All
crates version and publish in lockstep.

- API reference: <https://docs.rs/relora-core>
- Guides and project README: <https://github.com/ademrdev/relora>
- AI assistants: <https://raw.githubusercontent.com/ademrdev/relora/main/llms.txt>

## License

Dual-licensed under MIT or Apache-2.0, at your option.

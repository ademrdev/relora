# relora-postgres

Postgres driver on sqlx: connection pool (`Database`), transactions with savepoints/retry/timeout, value encode/decode, error mapping and schema-drift checking. Normally enabled through the facade's default `postgres` feature; depend on this directly only for driver-level APIs.

Part of [Relora](https://github.com/ademrdev/relora), an async-first
Rust ORM for Postgres and SQLite (0.1.2, early development). All
crates version and publish in lockstep.

- API reference: <https://docs.rs/relora-postgres>
- Guides and project README: <https://github.com/ademrdev/relora>
- AI assistants: <https://raw.githubusercontent.com/ademrdev/relora/main/llms.txt>

## License

Dual-licensed under MIT or Apache-2.0, at your option.

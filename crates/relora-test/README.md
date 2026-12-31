# relora-test

Real-database test support: per-test Postgres schema isolation (`TestDb`), private SQLite databases (`SqliteTestDb`), automatic migrations, factories, rollback/truncate isolation and query-count assertions. There is deliberately no mock database. Add it under `[dev-dependencies]` only.

Part of [Relora](https://github.com/ademrdev/relora), an async-first
Rust ORM for Postgres and SQLite (0.1.1, early development). All
crates version and publish in lockstep.

- API reference: <https://docs.rs/relora-test>
- Guides and project README: <https://github.com/ademrdev/relora>
- AI assistants: <https://raw.githubusercontent.com/ademrdev/relora/main/llms.txt>

## License

Dual-licensed under MIT or Apache-2.0, at your option.

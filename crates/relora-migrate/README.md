# relora-migrate

Migration runner library: discovery of paired `.up.sql`/`.down.sql` files, checksum validation, locking, transactional execution and compile-time embedding via `migrations!`. Backend features `postgres`/`sqlite` (both on by default). The `relora` facade re-exports it as `relora::migrate`.

Part of [Relora](https://github.com/ademrdev/relora), an async-first
Rust ORM for Postgres and SQLite (0.1.2, early development). All
crates version and publish in lockstep.

- API reference: <https://docs.rs/relora-migrate>
- Guides and project README: <https://github.com/ademrdev/relora>
- AI assistants: <https://raw.githubusercontent.com/ademrdev/relora/main/llms.txt>

## License

Dual-licensed under MIT or Apache-2.0, at your option.

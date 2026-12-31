# relora-macros

Procedural macros: `#[derive(Model)]`, `#[derive(TextEnum)]` and the `migrations!` embedding macro. Normally used through the `relora` facade re-exports; depend on this directly only when deriving against `relora-core` without the facade (see `#[relora(crate = "...")]`).

Part of [Relora](https://github.com/ademrdev/relora), an async-first
Rust ORM for Postgres and SQLite (0.1.1, early development). All
crates version and publish in lockstep.

- API reference: <https://docs.rs/relora-macros>
- Guides and project README: <https://github.com/ademrdev/relora>
- AI assistants: <https://raw.githubusercontent.com/ademrdev/relora/main/llms.txt>

## License

Dual-licensed under MIT or Apache-2.0, at your option.

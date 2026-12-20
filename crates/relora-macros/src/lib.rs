//! Procedural macros for Relora.
//!
//! - `#[derive(Model)]` generates table metadata, typed column
//!   constants, `NewX`/`UpdateX` companion types, the `Model` trait
//!   implementation, inherent Active Record methods, and
//!   `find_by_<field>` methods for unique columns.
//! - `#[derive(TextEnum)]` maps a unit-variant enum to stored text.
//! - `migrations!` embeds paired migration files at compile time
//!   (Phase 1; prefer the `relora::migrations!` /
//!   `relora_migrate::migrations!` wrappers).
//!
//! Generated code refers to `<crate>::core::...`, defaulting to
//! `::relora`. Override with `#[relora(crate = "relora_core")]`
//! when deriving against `relora-core` directly, or any path to a
//! facade that re-exports core as `core`.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used, clippy::panic))]

extern crate proc_macro;

mod active;
mod codegen;
mod companion;
mod migrations;
mod naming;
mod parse;
mod text_enum;
mod types;
mod validate;

/// Derive macro for Relora models.
///
/// The struct must have named fields and exactly one
/// `#[relora(primary_key)]` field (composite keys are not supported
/// in v1). Table name defaults to the pluralized `snake_case`
/// struct name; override with `#[relora(table = "users")]`.
///
/// Field attributes: `primary_key`, `generated`, `unique`,
/// `column = "name"`, `default`, `created_at`, `updated_at`,
/// `soft_delete`, `version`, `sensitive`, `skip`, `text_enum`.
#[proc_macro_derive(Model, attributes(relora))]
pub fn derive_model(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    match parse::parse_model(&input).and_then(|model| codegen::expand_model(&model)) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Derive macro for enums stored as `TEXT`.
///
/// Unit variants only; stored text defaults to `snake_case` of the
/// variant name, overridable with `#[relora(rename = "...")]`.
/// Implements `TextEnum`, `IntoValue`, `FromValue`, `Display`, and
/// `FromStr` from the Relora core crate.
#[proc_macro_derive(TextEnum, attributes(relora))]
pub fn derive_text_enum(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = syn::parse_macro_input!(input as syn::DeriveInput);
    match text_enum::expand_text_enum(&input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

/// Embeds paired migration files from a directory at compile time.
///
/// This is the implementation macro; prefer the `migrations!`
/// wrappers re-exported by `relora-migrate` and `relora`, which
/// supply the correct crate path:
///
/// ```ignore
/// let migrator = relora_migrate::Migrator::embedded(
///     relora_migrate::migrations!("./migrations"),
/// )?;
/// ```
///
/// The path is relative to the invoking crate's manifest directory,
/// or absolute. Files are paired and validated at compile time
/// (calendar-valid timestamp version, slug rules, matching up/down
/// names); contents are embedded with `include_str!`, so editing a
/// migration triggers a rebuild. Adding a brand-new file may
/// require touching a Rust source file for Cargo to re-run the
/// macro — a known limitation of compile-time directory reading.
#[proc_macro]
pub fn migrations(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    match migrations::expand_migrations(input) {
        Ok(tokens) => tokens,
        Err((message, span)) => {
            let mut tokens: proc_macro::TokenStream = format!("compile_error!({message:?})")
                .parse()
                .unwrap_or_else(|_| proc_macro::TokenStream::new());
            if let Some(span) = span {
                tokens = tokens
                    .into_iter()
                    .map(|mut tree| {
                        tree.set_span(span);
                        tree
                    })
                    .collect();
            }
            tokens
        }
    }
}

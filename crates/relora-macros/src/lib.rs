//! Procedural macros for Relora.
//!
//! Provides the `Model` derive macro. In Phase 0 this is a placeholder
//! that passes the annotated item through unchanged; the real derive
//! (metadata, typed column constants, `NewX`/`UpdateX` types, Active
//! Record methods) arrives in Phase 2.
//!
//! # MSRV
//!
//! Rust 1.100 (latest stable policy).

extern crate proc_macro;

/// Derive macro for Relora models.
///
/// Phase 0 placeholder: expands to nothing, leaving the struct unchanged.
/// The full derive is implemented in Phase 2; do not rely on generated
/// items yet.
#[proc_macro_derive(Model, attributes(relora))]
pub fn derive_model(_input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    proc_macro::TokenStream::new()
}

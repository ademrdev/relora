//! Generation of the `NewX` / `UpdateX` companion types.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::parse::{FieldDef, ModelDef};

/// Fields included in `NewX`: not generated, not managed.
pub(crate) fn new_fields<'a>(columns: &[&'a FieldDef]) -> Vec<&'a FieldDef> {
    columns
        .iter()
        .filter(|f| !f.is_managed())
        .copied()
        .collect()
}

/// Fields included in `UpdateX`: not primary key, not managed.
pub(crate) fn update_fields<'a>(columns: &[&'a FieldDef]) -> Vec<&'a FieldDef> {
    columns
        .iter()
        .filter(|f| !f.primary_key() && !f.is_managed())
        .copied()
        .collect()
}

/// Generates the `NewX` insert type.
pub(crate) fn new_type(model: &ModelDef, columns: &[&FieldDef]) -> TokenStream {
    let ident = &model.ident;
    let vis = &model.vis;
    let new_ident = format_ident!("New{ident}");
    let fields = new_fields(columns);
    let decls = fields.iter().map(|field| {
        let name = &field.ident;
        // Companion fields mirror the model field's visibility,
        // never the struct's: a private field stays private.
        let field_vis = &field.vis;
        let doc = field_doc(field, "insert");
        if field.has_default() {
            let ty = &field.ty;
            quote! {
                #[doc = #doc]
                #field_vis #name: ::core::option::Option<#ty>,
            }
        } else {
            let ty = &field.ty;
            quote! {
                #[doc = #doc]
                #field_vis #name: #ty,
            }
        }
    });
    let debug_impl = debug_impl(model, &new_ident, &fields);
    let doc = format!(
        "Insert type for `{ident}`: generated and managed columns are \
         excluded; `default` fields are `Option<T>` where `None` omits \
         the column so the database default applies."
    );
    quote! {
        #[doc = #doc]
        #[derive(Clone)]
        #vis struct #new_ident {
            #(#decls)*
        }
        #debug_impl
    }
}

/// Generates the `UpdateX` partial-update type.
pub(crate) fn update_type(model: &ModelDef, columns: &[&FieldDef]) -> TokenStream {
    let ident = &model.ident;
    let vis = &model.vis;
    let update_ident = format_ident!("Update{ident}");
    let fields = update_fields(columns);
    let decls = fields.iter().map(|field| {
        let name = &field.ident;
        let field_vis = &field.vis;
        let doc = field_doc(field, "update");
        // Non-nullable T -> Option<T>; nullable Option<U> ->
        // Option<Option<U>> (outer None = unchanged, Some(None) =
        // set NULL). Both are Option<FieldType>.
        let ty = &field.ty;
        quote! {
            #[doc = #doc]
            #field_vis #name: ::core::option::Option<#ty>,
        }
    });
    let debug_impl = debug_impl(model, &update_ident, &fields);
    let doc = format!(
        "Partial-update type for `{ident}`: `None` leaves a field \
         unchanged; for nullable fields `Some(None)` sets NULL. \
         Primary-key, generated, and managed columns are excluded."
    );
    quote! {
        #[doc = #doc]
        #[derive(Clone, Default)]
        #vis struct #update_ident {
            #(#decls)*
        }
        #debug_impl
    }
}

/// Doc comment for a generated `NewX`/`UpdateX` field.
fn field_doc(field: &FieldDef, kind: &str) -> String {
    if field.sensitive() {
        format!(
            "{kind} value for column `{}` (sensitive: redacted in Debug).",
            field.column
        )
    } else {
        format!("{kind} value for column `{}`.", field.column)
    }
}

/// Manual `Debug` redacting `sensitive` fields.
fn debug_impl(model: &ModelDef, type_ident: &syn::Ident, fields: &[&FieldDef]) -> TokenStream {
    let name = type_ident.to_string();
    let field_debugs = fields.iter().map(|field| {
        let field_name = &field.ident;
        let label = crate::naming::strip_raw(&field_name.to_string()).to_owned();
        if field.sensitive() {
            quote! {
                .field(#label, &"<redacted>")
            }
        } else {
            quote! {
                .field(#label, &self.#field_name)
            }
        }
    });
    let _ = model;
    quote! {
        impl ::core::fmt::Debug for #type_ident {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.debug_struct(#name)
                    #(#field_debugs)*
                    .finish()
            }
        }
    }
}

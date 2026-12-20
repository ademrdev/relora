//! `#[derive(TextEnum)]`: unit-variant enums stored as `TEXT`.
//!
//! Stored text defaults to `snake_case` of the variant name and can
//! be overridden per variant with `#[relora(rename = "...")]`.
//! Generates `TextEnum`, `IntoValue`, `FromValue`, `Display`, and
//! `FromStr` implementations against `<crate>::core` (default
//! `::relora`, overridable with `#[relora(crate = "...")]`).

use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, Meta};

use crate::naming::{snake_case, strip_raw};
use crate::parse::{parse_meta_list, string_value};

/// Expands a `#[derive(TextEnum)]` enum.
///
/// # Errors
///
/// Returns a spanned [`syn::Error`] for non-enums, variants with
/// fields, duplicate stored texts, or unknown attributes.
pub(crate) fn expand_text_enum(input: &DeriveInput) -> syn::Result<TokenStream> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "relora text enums cannot have generic parameters",
        ));
    }
    let Data::Enum(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            input,
            "relora TextEnum can only be derived for enums",
        ));
    };
    if data.variants.is_empty() {
        return Err(syn::Error::new_spanned(
            input,
            "relora TextEnum needs at least one variant",
        ));
    }
    let krate = parse_crate_attr(input)?;
    let ident = &input.ident;

    let variants = parse_variants(data)?;

    let as_text_arms = variants.iter().map(|(variant, text)| {
        quote! { Self::#variant => #text }
    });
    let from_text_arms = variants.iter().map(|(variant, text)| {
        quote! { #text => ::core::result::Result::Ok(Self::#variant) }
    });
    let name = ident.to_string();

    Ok(quote! {
        impl #krate::core::TextEnum for #ident {
            fn as_text(&self) -> &'static str {
                match self {
                    #(#as_text_arms),*
                }
            }

            fn from_text(
                text: &str,
                column: &str,
            ) -> #krate::core::Result<Self> {
                match text {
                    #(#from_text_arms,)*
                    _ => ::core::result::Result::Err(#krate::core::Error::decode(
                        column,
                        ::std::format!("unknown {} variant", #name),
                    )),
                }
            }
        }

        impl #krate::core::IntoValue for #ident {
            fn to_value(&self) -> #krate::core::Value {
                #krate::core::text_enum_to_value(self)
            }
        }

        impl #krate::core::ArrayElement for #ident {
            const ELEMENT_TYPE: #krate::core::ArrayElementType =
                #krate::core::ArrayElementType::Text;

            fn element_to_value(&self) -> #krate::core::Value {
                #krate::core::text_enum_to_value(self)
            }

            fn element_from_value(
                value: #krate::core::Value,
                column: &str,
            ) -> #krate::core::Result<Self> {
                #krate::core::text_enum_from_value(value, column)
            }
        }

        impl #krate::core::FromValue for #ident {
            fn from_value(
                value: #krate::core::Value,
                column: &str,
            ) -> #krate::core::Result<Self> {
                #krate::core::text_enum_from_value(value, column)
            }
        }

        impl ::core::fmt::Display for #ident {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str(#krate::core::TextEnum::as_text(self))
            }
        }

        impl ::core::str::FromStr for #ident {
            type Err = #krate::core::Error;

            fn from_str(text: &str) -> ::core::result::Result<Self, Self::Err> {
                #krate::core::TextEnum::from_text(text, #name)
            }
        }
    })
}

/// Parses variants and their stored texts.
fn parse_variants(data: &syn::DataEnum) -> syn::Result<Vec<(&syn::Ident, String)>> {
    let mut variants: Vec<(&syn::Ident, String)> = Vec::new();
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                variant,
                "relora TextEnum variants cannot have fields",
            ));
        }
        let mut text = snake_case(strip_raw(&variant.ident.to_string()));
        let mut rename_set = false;
        for attr in &variant.attrs {
            if !attr.path().is_ident("relora") {
                continue;
            }
            for meta in parse_meta_list(attr)? {
                match &meta {
                    Meta::NameValue(nv) if nv.path.is_ident("rename") => {
                        if rename_set {
                            return Err(syn::Error::new_spanned(nv, "duplicate relora rename"));
                        }
                        rename_set = true;
                        text = string_value(nv)?;
                    }
                    other => {
                        return Err(syn::Error::new_spanned(
                            other,
                            "unknown relora variant attribute; expected rename = \"...\"",
                        ));
                    }
                }
            }
        }
        if text.is_empty() {
            return Err(syn::Error::new_spanned(
                variant,
                "relora TextEnum stored text cannot be empty",
            ));
        }
        if variants.iter().any(|(_, seen)| *seen == text) {
            return Err(syn::Error::new_spanned(
                variant,
                format!("duplicate stored text {text:?} in TextEnum"),
            ));
        }
        variants.push((&variant.ident, text));
    }

    Ok(variants)
}

/// Parses `#[relora(crate = "...")]` on the enum.
fn parse_crate_attr(input: &DeriveInput) -> syn::Result<syn::Path> {
    let mut krate: Option<syn::Path> = None;
    for attr in &input.attrs {
        if !attr.path().is_ident("relora") {
            continue;
        }
        for meta in parse_meta_list(attr)? {
            match &meta {
                Meta::NameValue(nv) if nv.path.is_ident("crate") => {
                    if krate.is_some() {
                        return Err(syn::Error::new_spanned(nv, "duplicate relora crate"));
                    }
                    let text = string_value(nv)?;
                    krate = Some(syn::parse_str::<syn::Path>(&text).map_err(|_| {
                        syn::Error::new_spanned(nv, format!("invalid relora crate path {text:?}"))
                    })?);
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "unknown relora attribute; expected crate = \"...\"",
                    ));
                }
            }
        }
    }
    match krate {
        Some(path) => Ok(path),
        None => syn::parse_str("::relora")
            .map_err(|e| syn::Error::new(proc_macro2::Span::call_site(), e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(src: &str) -> syn::Result<String> {
        let input: DeriveInput = syn::parse_str(src).unwrap();
        expand_text_enum(&input).map(|tokens| tokens.to_string())
    }

    #[test]
    fn expands_variants_with_rename() {
        let out = expand(
            r#"
            enum Status {
                Active,
                #[relora(rename = "on-hold")]
                OnHold,
            }
            "#,
        )
        .unwrap();
        assert!(out.contains("\"active\""), "{out}");
        assert!(out.contains("\"on-hold\""), "{out}");
        assert!(out.contains("TextEnum"), "{out}");
    }

    #[test]
    fn rejects_bad_enums() {
        assert!(
            expand("struct A;")
                .unwrap_err()
                .to_string()
                .contains("only be derived for enums")
        );
        assert!(
            expand("enum A { B(i64) }")
                .unwrap_err()
                .to_string()
                .contains("cannot have fields")
        );
        assert!(
            expand("enum A {}")
                .unwrap_err()
                .to_string()
                .contains("at least one variant")
        );
        assert!(
            expand("enum A { B, #[relora(rename = \"b\")] C }")
                .unwrap_err()
                .to_string()
                .contains("duplicate stored text")
        );
        // Duplicate rename / crate attributes are rejected, not
        // last-one-wins.
        assert!(
            expand("enum A { #[relora(rename = \"x\", rename = \"y\")] B }")
                .unwrap_err()
                .to_string()
                .contains("duplicate relora rename")
        );
        assert!(
            expand("#[relora(crate = \"relora_core\", crate = \"relora\")] enum A { B }")
                .unwrap_err()
                .to_string()
                .contains("duplicate relora crate")
        );
        // Multi-segment attribute paths are not relora attributes.
        assert!(
            expand("enum A { #[relora(foo::rename = \"x\")] B }")
                .unwrap_err()
                .to_string()
                .contains("unknown relora variant attribute")
        );
    }
}

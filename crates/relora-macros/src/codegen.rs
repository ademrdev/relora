//! Code generation for `#[derive(Model)]`.
//!
//! Generates, next to the user's struct:
//!
//! - one typed `Column` constant per column (`User::EMAIL`),
//! - `NewX` (insert) and `UpdateX` (partial update) types,
//! - the `Model` trait implementation (metadata + value mapping),
//! - `find_by_<field>` for each `unique` column.
//!
//! All paths go through `<crate>::core::...` (default `::relora`,
//! overridable with `#[relora(crate = "...")]`) so the user crate
//! needs no direct `relora-core` dependency.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};
use syn::Type;

use crate::companion::{new_fields, new_type, update_fields, update_type};
use crate::naming::strip_raw;
use crate::parse::{FieldDef, ModelDef};
use crate::types::{is_u8, option_inner, scalar_kind, vec_inner};

/// Expands a parsed model into generated items.
///
/// # Errors
///
/// Currently infallible after parsing; returns [`syn::Result`] so
/// future checks can report spanned errors.
pub(crate) fn expand_model(model: &ModelDef) -> syn::Result<TokenStream> {
    let columns: Vec<&FieldDef> = model.fields.iter().filter(|f| !f.skip()).collect();
    let pk = columns
        .iter()
        .find(|f| f.primary_key())
        .ok_or_else(|| syn::Error::new_spanned(&model.ident, "missing primary key"))?;

    let consts = column_consts(model, &columns);
    let new_type = new_type(model, &columns);
    let update_type = update_type(model, &columns);
    let model_impl = model_impl(model, &columns, pk);
    let finders = finders(model, &columns);
    let active = crate::active::active_methods(model, pk);
    let relations = crate::relation_codegen::relation_items(model, pk);

    Ok(quote! {
        #consts
        #new_type
        #update_type
        #model_impl
        #finders
        #active
        #relations
    })
}

/// `impl User { pub const EMAIL: Column<Self, String> = ...; }`
fn column_consts(model: &ModelDef, columns: &[&FieldDef]) -> TokenStream {
    let krate = &model.krate;
    let ident = &model.ident;
    let consts = columns.iter().enumerate().map(|(index, field)| {
        // Mirror the field's visibility, never the struct's: a
        // private field must not gain a public column constant.
        let vis = &field.vis;
        let const_name = field.const_name();
        let ty = &field.ty;
        let doc = format!("Typed column `{}` of `{}`.", field.column, ident);
        quote! {
            #[doc = #doc]
            #vis const #const_name: #krate::core::Column<Self, #ty> =
                #krate::core::Column::new(
                    <Self as #krate::core::Model>::TABLE.columns[#index],
                );
        }
    });
    quote! {
        impl #ident {
            #(#consts)*
        }
    }
}

/// Flag expression for one column's metadata.
fn flags_expr(model: &ModelDef, field: &FieldDef) -> TokenStream {
    let krate = &model.krate;
    let mut flags: Vec<TokenStream> = Vec::new();
    let mut push = |name: &str| {
        let ident = format_ident!("{name}");
        flags.push(quote! { #krate::core::ColumnFlags::#ident });
    };
    if field.nullable_inner.is_some() {
        push("NULLABLE");
    }
    if field.primary_key() {
        push("PRIMARY_KEY");
    }
    if field.generated() {
        push("GENERATED");
    }
    if field.unique() {
        push("UNIQUE");
    }
    if field.has_default() {
        push("HAS_DEFAULT");
    }
    if field.created_at() {
        push("CREATED_AT");
    }
    if field.updated_at() {
        push("UPDATED_AT");
    }
    if field.soft_delete() {
        push("SOFT_DELETE");
    }
    if field.version() {
        push("VERSION");
    }
    if field.sensitive() {
        push("SENSITIVE");
    }
    if flags.is_empty() {
        quote! { #krate::core::ColumnFlags::NONE }
    } else {
        let mut iter = flags.into_iter();
        let first = iter.next().unwrap_or_else(|| quote! {});
        iter.fold(first, |acc, flag| quote! { #acc.union(#flag) })
    }
}

/// Expression converting `&FieldType` (bound as `expr`) to `Value`.
fn to_value_expr(model: &ModelDef, field: &FieldDef, expr: &TokenStream) -> TokenStream {
    let krate = &model.krate;
    if field.is_enum() {
        if field.nullable_inner.is_some() {
            quote! {
                match #expr {
                    ::core::option::Option::Some(__v) =>
                        #krate::core::text_enum_to_value(__v),
                    ::core::option::Option::None => #krate::core::Value::Null,
                }
            }
        } else {
            quote! { #krate::core::text_enum_to_value(#expr) }
        }
    } else {
        quote! { #krate::core::IntoValue::to_value(#expr) }
    }
}

/// Expression converting a `Value` (bound as `expr`) to the field
/// type, with `?` propagation.
fn from_value_expr(model: &ModelDef, field: &FieldDef, expr: &TokenStream) -> TokenStream {
    let krate = &model.krate;
    let column = &field.column;
    if field.is_enum() {
        if let Some(inner) = &field.nullable_inner {
            quote! {
                match #expr {
                    #krate::core::Value::Null => ::core::option::Option::None,
                    __v => ::core::option::Option::Some(
                        #krate::core::text_enum_from_value::<#inner>(__v, #column)?,
                    ),
                }
            }
        } else {
            let ty = &field.ty;
            quote! { #krate::core::text_enum_from_value::<#ty>(#expr, #column)? }
        }
    } else {
        let ty = &field.ty;
        quote! {
            <#ty as #krate::core::FromValue>::from_value(#expr, #column)?
        }
    }
}

/// `ColumnType` expression for a field, derived syntactically
/// from its declared type by exact known path (see
/// `crate::types`): `foo::String` / `foo::Value` are custom
/// types recording `Unknown` (cursor type validation then skips
/// the column), never misrecorded as TEXT/JSONB. Bare `Value`
/// is the one exception, treated as `serde_json::Value`.
/// `Vec<u8>` records `Bytes` (single BYTEA) while
/// `Vec<Option<u8>>` records `Array(Bytes)` (BYTEA[]).
fn column_type_expr(model: &ModelDef, field: &FieldDef) -> TokenStream {
    let krate = &model.krate;
    if field.is_enum() {
        return quote! { #krate::core::ColumnType::Text };
    }
    let ty = field.nullable_inner.as_ref().unwrap_or(&field.ty);
    if let Some(inner) = vec_inner(ty) {
        if is_u8(&inner) {
            return quote! { #krate::core::ColumnType::Bytes };
        }
        let element_ty = option_inner(&inner).unwrap_or(inner);
        let element = if is_u8(&element_ty) {
            Some("Bytes")
        } else {
            scalar_kind(&element_ty)
        };
        return if let Some(name) = element {
            let name = format_ident!("{name}");
            quote! {
                #krate::core::ColumnType::Array(
                    #krate::core::ArrayElementType::#name
                )
            }
        } else {
            quote! { #krate::core::ColumnType::Unknown }
        };
    }
    if let Some(name) = scalar_kind(ty) {
        let name = format_ident!("{name}");
        quote! { #krate::core::ColumnType::#name }
    } else {
        quote! { #krate::core::ColumnType::Unknown }
    }
}

/// Match arms for `Model::value_at`: convert only the
/// requested column, so relation loading extracts keys without
/// cloning every column value of every row.
fn value_at_arms(model: &ModelDef, columns: &[&FieldDef]) -> Vec<TokenStream> {
    columns
        .iter()
        .enumerate()
        .map(|(index, field)| {
            let name = &field.ident;
            let converted = to_value_expr(model, field, &quote! { &self.#name });
            quote! { #index => ::core::option::Option::Some(#converted), }
        })
        .collect()
}

/// `values()` conversion expressions, one per column.
fn value_exprs(model: &ModelDef, columns: &[&FieldDef]) -> Vec<TokenStream> {
    columns
        .iter()
        .map(|field| {
            let name = &field.ident;
            to_value_expr(model, field, &quote! { &self.#name })
        })
        .collect()
}

/// The `Model` trait implementation.
fn model_impl(model: &ModelDef, columns: &[&FieldDef], pk: &FieldDef) -> TokenStream {
    let krate = &model.krate;
    let ident = &model.ident;
    let new_ident = format_ident!("New{ident}");
    let update_ident = format_ident!("Update{ident}");
    let table = &model.table;
    let pk_ty = &pk.ty;

    let metas = columns
        .iter()
        .map(|field| {
            let column = &field.column;
            let field_name = field.ident.to_string();
            let field_name = strip_raw(&field_name);
            let flags = flags_expr(model, field);
            let column_ty = column_type_expr(model, field);
            quote! {
                #krate::core::ColumnMeta::with_type(
                    #column, #field_name, #flags, #column_ty
                )
            }
        })
        .collect::<Vec<_>>();

    let values = value_exprs(model, columns);

    let from_fields = model
        .fields
        .iter()
        .map(|field| {
            let name = &field.ident;
            if field.skip() {
                quote! { #name: ::core::default::Default::default() }
            } else {
                let column = &field.column;
                let converted = from_value_expr(model, field, &quote! { __value });
                quote! {
                    #name: {
                        let __value = __iter.next().ok_or_else(|| {
                            #krate::core::Error::decode(#column, "missing column value")
                        })?;
                        #converted
                    }
                }
            }
        })
        .collect::<Vec<_>>();

    let pk_name = &pk.ident;
    let pk_value = to_value_expr(model, pk, &quote! { &self.#pk_name });

    let value_at_arms = value_at_arms(model, columns);

    let relations_const = crate::relation_codegen::relations_const(model);
    let new_pushes = new_pushes(model, columns);
    let update_pushes = update_pushes(model, columns);

    quote! {
        impl #krate::core::Model for #ident {
            type Pk = #pk_ty;
            type New = #new_ident;
            type Update = #update_ident;

            const TABLE: #krate::core::TableMeta = #krate::core::TableMeta {
                name: #table,
                columns: &[#(#metas),*],
            };

            #relations_const

            fn values(&self) -> ::std::vec::Vec<#krate::core::Value> {
                ::std::vec![#(#values),*]
            }

            fn value_at(&self, index: usize) -> ::core::option::Option<#krate::core::Value> {
                match index {
                    #(#value_at_arms)*
                    _ => ::core::option::Option::None,
                }
            }

            fn from_values(
                values: ::std::vec::Vec<#krate::core::Value>,
            ) -> #krate::core::Result<Self> {
                #krate::core::check_value_count(&Self::TABLE, &values)?;
                let mut __iter = values.into_iter();
                ::core::result::Result::Ok(Self {
                    #(#from_fields),*
                })
            }

            fn pk_value(&self) -> #krate::core::Value {
                #pk_value
            }

            fn new_values(
                new: &Self::New,
            ) -> ::std::vec::Vec<(&'static str, #krate::core::Value)> {
                let mut __values = ::std::vec::Vec::new();
                #(#new_pushes)*
                __values
            }

            fn update_values(
                update: &Self::Update,
            ) -> ::std::vec::Vec<(&'static str, #krate::core::Value)> {
                let mut __values = ::std::vec::Vec::new();
                #(#update_pushes)*
                __values
            }
        }
    }
}

/// Push statements for `new_values`.
fn new_pushes(model: &ModelDef, columns: &[&FieldDef]) -> Vec<TokenStream> {
    new_fields(columns)
        .iter()
        .map(|field| {
            let name = &field.ident;
            let column = &field.column;
            if field.has_default() {
                let converted = to_value_expr(model, field, &quote! { __v });
                quote! {
                    if let ::core::option::Option::Some(__v) = &new.#name {
                        __values.push((#column, #converted));
                    }
                }
            } else {
                let converted = to_value_expr(model, field, &quote! { &new.#name });
                quote! {
                    __values.push((#column, #converted));
                }
            }
        })
        .collect()
}

/// Push statements for `update_values`.
fn update_pushes(model: &ModelDef, columns: &[&FieldDef]) -> Vec<TokenStream> {
    update_fields(columns)
        .iter()
        .map(|field| {
            let name = &field.ident;
            let column = &field.column;
            let converted = to_value_expr(model, field, &quote! { __v });
            quote! {
                if let ::core::option::Option::Some(__v) = &update.#name {
                    __values.push((#column, #converted));
                }
            }
        })
        .collect()
}

/// `find_by_<field>` inherent methods for unique columns.
///
/// Built on the query builder, so soft-deleted rows are excluded
/// by default and no generated SQL crosses the executor boundary
/// from user code. Nullable unique columns take `Option<Inner>`:
/// `None` matches NULL via `IS NULL`.
fn finders(model: &ModelDef, columns: &[&FieldDef]) -> TokenStream {
    let krate = &model.krate;
    let ident = &model.ident;
    let methods = columns.iter().filter(|f| f.unique()).map(|field| {
        // Mirror the field's visibility, never the struct's.
        let vis = &field.vis;
        let method = format_ident!("find_by_{}", strip_raw(&field.ident.to_string()));
        let param = &field.ident;
        let const_name = field.const_name();
        let (param_ty, value_expr) = finder_param(field);
        let nullable_note = if field.nullable_inner.is_some() {
            " The column is nullable: pass `None` to match NULL."
        } else {
            ""
        };
        let doc = format!(
            "Finds the `{ident}` row with the given `{}` (unique column), \
             or `None` when no row matches. Soft-deleted rows are \
             excluded, as everywhere by default.{nullable_note}",
            field.column
        );
        quote! {
            #[doc = #doc]
            ///
            /// # Errors
            ///
            /// Returns an error when the query fails or more than one
            /// row matches (unique constraint missing in the schema).
            #vis async fn #method(
                executor: &impl #krate::core::Executor,
                #param: #param_ty,
            ) -> #krate::core::Result<::core::option::Option<Self>> {
                #krate::core::Query::<Self>::new()
                    .filter(Self::#const_name.eq(#value_expr))
                    .fetch_optional(executor)
                    .await
            }
        }
    });
    quote! {
        impl #ident {
            #(#methods)*
        }
    }
}

/// Parameter type and conversion expression for a finder argument,
/// producing a value of the field type for `Column::eq`:
/// `String` fields take `&str`, `Vec<u8>` takes `&[u8]`, nullable
/// fields take `Option<Inner>` (with the same `&str`/`&[u8]`
/// adaptation inside), everything else is passed by value.
fn finder_param(field: &FieldDef) -> (TokenStream, TokenStream) {
    let param = &field.ident;
    if let Some(inner) = &field.nullable_inner {
        let (inner_ty, converted) = adapted_param(inner, &quote! { __v });
        (
            quote! { ::core::option::Option<#inner_ty> },
            quote! {
                match #param {
                    ::core::option::Option::Some(__v) =>
                        ::core::option::Option::Some(#converted),
                    ::core::option::Option::None =>
                        ::core::option::Option::None,
                }
            },
        )
    } else {
        adapted_param(&field.ty, &quote! { #param })
    }
}

/// `&str` for `String`, `&[u8]` for `Vec<u8>`, else the type
/// itself; the expression converts the bound name to the field
/// type.
fn adapted_param(ty: &Type, bound: &TokenStream) -> (TokenStream, TokenStream) {
    if scalar_kind(ty) == Some("Text") {
        (quote! { &str }, quote! { #bound.to_owned() })
    } else if vec_inner(ty).is_some_and(|inner| is_u8(&inner)) {
        (quote! { &[u8] }, quote! { #bound.to_vec() })
    } else {
        (quote! { #ty }, quote! { #bound })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_model;

    fn expand(src: &str) -> String {
        let input: syn::DeriveInput = syn::parse_str(src).unwrap();
        let model = parse_model(&input).unwrap();
        expand_model(&model).unwrap().to_string()
    }

    #[test]
    fn expansion_contains_generated_items() {
        let out = expand(
            r"
            pub struct User {
                #[relora(primary_key, generated)]
                pub id: i64,
                #[relora(unique)]
                pub email: String,
                pub nickname: Option<String>,
                #[relora(default)]
                pub age: i32,
                #[relora(sensitive)]
                pub password_hash: String,
            }
            ",
        );
        for needle in [
            "NewUser",
            "UpdateUser",
            "find_by_email",
            "EMAIL",
            "PASSWORD_HASH",
            "users",
            "ColumnFlags :: PRIMARY_KEY",
            "<redacted>",
        ] {
            assert!(out.contains(needle), "missing {needle} in expansion");
        }
    }

    #[test]
    fn companion_fields_mirror_field_visibility() {
        let out = expand(
            r"
            pub struct User {
                #[relora(primary_key, generated)]
                pub id: i64,
                pub email: String,
                secret: String,
                pub(crate) nickname: Option<String>,
            }
            ",
        );
        // NewUser/UpdateUser: pub stays pub, private stays
        // private, pub(crate) stays pub(crate) — never widened
        // to the struct's pub.
        assert!(out.contains("pub email : String"), "{out}");
        assert!(out.contains("secret : String"), "{out}");
        assert!(!out.contains("pub secret"), "{out}");
        assert!(out.contains("pub (crate) nickname"), "{out}");
    }

    #[test]
    fn expansion_records_column_types_and_nullable_finder() {
        let out = expand(
            r"
            pub struct User {
                #[relora(primary_key, generated)]
                pub id: i64,
                #[relora(unique)]
                pub email: Option<String>,
                pub tags: Vec<i64>,
                pub scores: Vec<Option<Uuid>>,
            }
            ",
        );
        assert!(out.contains("ColumnType :: I64"), "{out}");
        assert!(out.contains("ColumnType :: Text"), "{out}");
        assert!(
            out.contains("ColumnType :: Array (:: relora :: core :: ArrayElementType :: I64)"),
            "{out}"
        );
        assert!(
            out.contains("ColumnType :: Array (:: relora :: core :: ArrayElementType :: Uuid)"),
            "{out}"
        );
        // Nullable unique finder takes Option<&str>.
        assert!(out.contains("find_by_email"), "{out}");
        assert!(out.contains("option :: Option < & str >"), "{out}");
    }

    #[test]
    fn column_consts_and_finders_mirror_field_visibility() {
        let out = expand(
            r"
            pub struct User {
                #[relora(primary_key, generated)]
                pub id: i64,
                #[relora(unique)]
                secret_email: String,
                #[relora(unique)]
                pub(crate) handle: String,
                pub nickname: Option<String>,
            }
            ",
        );
        // Private field: private const and private finder, even
        // though the struct is pub.
        assert!(out.contains("const SECRET_EMAIL"), "{out}");
        assert!(!out.contains("pub const SECRET_EMAIL"), "{out}");
        assert!(out.contains("async fn find_by_secret_email"), "{out}");
        assert!(!out.contains("pub async fn find_by_secret_email"), "{out}");
        // pub(crate) field: pub(crate) const and finder.
        assert!(out.contains("pub (crate) const HANDLE"), "{out}");
        assert!(out.contains("pub (crate) async fn find_by_handle"), "{out}");
        // pub field stays pub.
        assert!(out.contains("pub const NICKNAME"), "{out}");
        assert!(out.contains("pub const ID"), "{out}");
    }

    #[test]
    fn column_types_exact_paths_and_bytea_array() {
        let out = expand(
            r"
            pub struct Doc {
                #[relora(primary_key)]
                pub id: i64,
                pub blob: Vec<u8>,
                pub chunks: Vec<Option<u8>>,
                pub meta: serde_json::Value,
                pub bare: Value,
                pub custom_text: foo::String,
                pub custom_json: foo::Value,
                pub custom_uuid: foo::Uuid,
                pub when: jiff::Timestamp,
                pub bare_when: Timestamp,
                pub day: jiff::civil::Date,
                pub clock: civil::Time,
                pub via_facade: relora::jiff::Timestamp,
                pub tags: Vec<foo::String>,
            }
            ",
        );
        // Vec<u8> = Bytes; Vec<Option<u8>> = Array(Bytes).
        assert!(out.contains("ColumnType :: Bytes"), "{out}");
        assert!(
            out.contains("ColumnType :: Array (:: relora :: core :: ArrayElementType :: Bytes)"),
            "{out}"
        );
        // serde_json::Value and bare Value record Json; the
        // jiff Timestamp paths (qualified, bare, and through the
        // facade re-export) record Timestamp, and civil
        // Date/Time record Date/Time.
        assert_eq!(out.matches("ColumnType :: Json").count(), 2, "{out}");
        assert_eq!(out.matches("ColumnType :: Timestamp").count(), 3, "{out}");
        assert!(out.contains("ColumnType :: Date"), "{out}");
        assert!(out.contains("ColumnType :: Time"), "{out}");
        // foo::String / foo::Value / foo::Uuid / Vec<foo::String>
        // are custom types: Unknown, never Text/Json/Uuid.
        assert_eq!(out.matches("ColumnType :: Unknown").count(), 4, "{out}");
        assert!(!out.contains("ColumnType :: Text"), "{out}");
        assert!(!out.contains("ColumnType :: Uuid"), "{out}");
    }

    #[test]
    fn raw_identifier_field_expands() {
        let out = expand(
            r"
            pub struct Event {
                #[relora(primary_key, generated)]
                pub id: i64,
                #[relora(unique)]
                pub r#type: String,
            }
            ",
        );
        assert!(out.contains("find_by_type"), "{out}");
        assert!(!out.contains("find_by_r"), "{out}");
        assert!(out.contains("\"type\""), "{out}");
    }

    #[test]
    fn crate_path_override_is_used() {
        let out = expand(
            r#"
            #[relora(crate = "relora_core")]
            struct Item {
                #[relora(primary_key)]
                id: i64,
            }
            "#,
        );
        assert!(out.contains("relora_core :: core :: Model"), "{out}");
        assert!(!out.contains(":: relora :: core"), "{out}");
    }
}

//! Relation declarations: parsing and validation (code
//! generation lives in `relation_codegen`).
//!
//! Relations are declared on the struct, never as fields:
//!
//! ```ignore
//! #[derive(Model)]
//! #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! #[relora(has_one(target = Profile, foreign_key = "user_id"))]
//! pub struct User { /* columns only */ }
//! ```
//!
//! `name` defaults to the `snake_case` target name (pluralized
//! for `has_many`); `foreign_key` is always required and
//! explicit; `local_key` defaults to the primary-key column of
//! the table it lives on (source for `has_many`/`has_one`,
//! target for `belongs_to`). Keys are database column names.
//!
//! Code generation (in `relation_codegen`) emits, per relation:
//! a typed descriptor constant (`User::POSTS:
//! Relation<User, Post, UserPosts>`, visibility mirroring the
//! struct), the marker type, a lazy accessor method
//! (`user.posts(&db).await`), an eager accessor trait for
//! `Loaded` rows, and a const assertion that the target-side
//! key column exists on the target model — the derive cannot
//! see the target's fields, so that check runs against its
//! static metadata at compile time.

use proc_macro2::Span;
use syn::punctuated::Punctuated;
use syn::{Meta, Path, Token, Type};

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_codegen;
#[cfg(test)]
mod tests_validate;
mod validate;

pub(crate) use validate::validate_relations;

use crate::naming::{pascal_case, pluralize, screaming_snake_case, snake_case, strip_raw};

/// Relation cardinality/direction as declared.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum RelationKindDef {
    /// `has_many`: foreign key on the target table.
    HasMany,
    /// `has_one`: foreign key on the target table.
    HasOne,
    /// `belongs_to`: foreign key on the source table.
    BelongsTo,
}

impl RelationKindDef {
    /// Declaration spelling.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::HasMany => "has_many",
            Self::HasOne => "has_one",
            Self::BelongsTo => "belongs_to",
        }
    }

    /// `relora_core::RelationKind` variant name.
    pub(crate) fn variant(self) -> &'static str {
        match self {
            Self::HasMany => "HasMany",
            Self::HasOne => "HasOne",
            Self::BelongsTo => "BelongsTo",
        }
    }
}

/// A parsed relation declaration.
pub(crate) struct RelationDef {
    /// Relation/accessor name (`snake_case`, defaults resolved).
    pub name: String,
    /// Cardinality/direction.
    pub kind: RelationKindDef,
    /// Target model type path as written (`Post`,
    /// `crate::models::Post`, `Self` for self-relations).
    pub target: Path,
    /// Foreign-key column name (always explicit).
    pub foreign_key: String,
    /// Referenced column name; `None` means the primary-key
    /// default, resolved during code generation.
    pub local_key: Option<String>,
    /// Span of the whole declaration, for spanned errors and
    /// for the target-column const assertion.
    pub span: Span,
}

impl RelationDef {
    /// Descriptor-constant name: `posts` -> `POSTS`.
    pub(crate) fn const_name(&self) -> syn::Ident {
        syn::Ident::new(&screaming_snake_case(&self.name), self.span)
    }

    /// Marker type name: model `User` + relation `edited_posts`
    /// -> `UserEditedPosts`. The marker is generated next to the
    /// model and recorded in `Loaded` include sets.
    pub(crate) fn marker_name(&self, model_ident: &syn::Ident) -> String {
        format!(
            "{}{}",
            strip_raw(&model_ident.to_string()),
            pascal_case(&self.name)
        )
    }
}

/// `true` for attribute keys that only make sense inside a
/// relation declaration (or as one), used to give a targeted
/// error when they appear on a field or bare on the struct.
pub(crate) fn is_relation_key(name: &str) -> bool {
    matches!(
        name,
        "has_many" | "has_one" | "belongs_to" | "target" | "foreign_key" | "local_key"
    )
}

/// Error for a relation declaration (or one of its keys) placed
/// on a field: relations are methods/metadata, never fields.
pub(crate) fn field_misuse_error(meta: &Meta) -> syn::Error {
    syn::Error::new_spanned(
        meta,
        "relations are declared on the struct, not on a field; model structs hold \
         columns only (no relation fields), e.g. \
         #[relora(has_many(name = \"posts\", target = Post, foreign_key = \"author_id\"))]",
    )
}

/// Parses one `has_many(...)` / `has_one(...)` /
/// `belongs_to(...)` struct-level declaration.
///
/// # Errors
///
/// Spanned errors for unknown/duplicate keys, a missing
/// `target` or `foreign_key`, a non-path target, or a target
/// carrying generic arguments.
pub(crate) fn parse_relation(meta: &Meta, model_ident: &syn::Ident) -> syn::Result<RelationDef> {
    let Meta::List(list) = meta else {
        return Err(declaration_shape_error(meta));
    };
    let kind = match list.path.get_ident().map(ToString::to_string).as_deref() {
        Some("has_many") => RelationKindDef::HasMany,
        Some("has_one") => RelationKindDef::HasOne,
        Some("belongs_to") => RelationKindDef::BelongsTo,
        _ => return Err(declaration_shape_error(meta)),
    };
    let args = list.parse_args_with(Punctuated::<RelationArg, Token![,]>::parse_terminated)?;
    let mut name: Option<String> = None;
    let mut target: Option<Path> = None;
    let mut foreign_key: Option<String> = None;
    let mut local_key: Option<String> = None;
    for arg in &args {
        match arg.key.as_str() {
            "name" => set_once(&mut name, arg.string()?, arg, "name")?,
            "foreign_key" => set_once(&mut foreign_key, arg.string()?, arg, "foreign_key")?,
            "local_key" => set_once(&mut local_key, arg.string()?, arg, "local_key")?,
            "target" => set_once(&mut target, arg.target_path()?, arg, "target")?,
            key => {
                return Err(syn::Error::new(
                    arg.span,
                    format!(
                        "unknown {} argument {key:?}; expected name, target, \
                         foreign_key, or local_key",
                        kind.as_str()
                    ),
                ));
            }
        }
    }
    let target = target.ok_or_else(|| {
        syn::Error::new_spanned(
            meta,
            format!(
                "{} relation is missing target = Model, e.g. \
                 #[relora({}(target = Post, foreign_key = \"author_id\"))]",
                kind.as_str(),
                kind.as_str()
            ),
        )
    })?;
    let foreign_key = foreign_key.ok_or_else(|| {
        syn::Error::new_spanned(
            meta,
            format!(
                "{} relation is missing foreign_key = \"...\": the foreign-key \
                 column is always explicit, never guessed from the target name",
                kind.as_str()
            ),
        )
    })?;
    let name = name.unwrap_or_else(|| default_name(kind, &target, model_ident));
    // `target = Self` is rewritten to the model name: generated
    // code also lives outside impls (the target-column const
    // assertion), where `Self` is not in scope.
    let target = if target.leading_colon.is_none()
        && target.segments.len() == 1
        && target
            .segments
            .first()
            .is_some_and(|segment| segment.ident == "Self")
    {
        Path::from(model_ident.clone())
    } else {
        target
    };
    Ok(RelationDef {
        name,
        kind,
        target,
        foreign_key,
        local_key,
        span: syn::spanned::Spanned::span(meta),
    })
}

/// Error for `has_many` used without its argument list (bare
/// flag or `has_many = Post`).
pub(crate) fn declaration_shape_error(meta: &Meta) -> syn::Error {
    syn::Error::new_spanned(
        meta,
        "relations are declared as #[relora(has_many(name = \"posts\", \
         target = Post, foreign_key = \"author_id\"))] (likewise has_one / belongs_to)",
    )
}

/// One `key = value` argument inside a relation declaration.
///
/// Parsed manually instead of as [`Meta`] so `target` can be
/// read as a type: as a meta name-value, `target = Vec<Post>`
/// would fail inside syn's expression parser ("comparison
/// operators cannot be chained") before the derive could give
/// its own spanned error.
struct RelationArg {
    /// Argument key (`name`, `target`, `foreign_key`,
    /// `local_key`, or an unknown key kept for the error).
    key: String,
    /// String-literal value, when written as one.
    string: Option<String>,
    /// Type value, when not written as a string literal.
    ty: Option<Type>,
    /// Span of the whole argument.
    span: Span,
}

impl syn::parse::Parse for RelationArg {
    fn parse(input: syn::parse::ParseStream<'_>) -> syn::Result<Self> {
        let key: syn::Ident = input.parse()?;
        let span = key.span();
        input.parse::<Token![=]>()?;
        if input.peek(syn::LitStr) {
            let lit: syn::LitStr = input.parse()?;
            Ok(Self {
                key: strip_raw(&key.to_string()).to_owned(),
                string: Some(lit.value()),
                ty: None,
                span,
            })
        } else {
            let ty: Type = input.parse()?;
            Ok(Self {
                key: strip_raw(&key.to_string()).to_owned(),
                string: None,
                ty: Some(ty),
                span,
            })
        }
    }
}

impl RelationArg {
    /// String value of a `name`/`foreign_key`/`local_key`
    /// argument.
    fn string(&self) -> syn::Result<String> {
        self.string.clone().ok_or_else(|| {
            syn::Error::new(
                self.span,
                format!("relation {} must be a string literal", self.key),
            )
        })
    }

    /// Checked model path of a `target` argument.
    fn target_path(&self) -> syn::Result<Path> {
        let Some(Type::Path(path)) = &self.ty else {
            return Err(syn::Error::new(
                self.span,
                "relation target must be a model type path, e.g. target = Post",
            ));
        };
        if path.qself.is_some() {
            return Err(syn::Error::new(
                self.span,
                "relation target must be a plain model type path, e.g. target = Post",
            ));
        }
        let path = &path.path;
        if path
            .segments
            .iter()
            .any(|segment| !matches!(segment.arguments, syn::PathArguments::None))
        {
            return Err(syn::Error::new(
                self.span,
                "relation target cannot carry generic arguments; models have no generics",
            ));
        }
        // Bare scalar/collection names are never models; reject
        // here with a clear message instead of a trait-bound
        // error in generated code. Qualified paths
        // (`models::String`) pass.
        if path.segments.len() == 1 && path.leading_colon.is_none() {
            let only = path.segments.first().map_or_else(String::new, |segment| {
                strip_raw(&segment.ident.to_string()).to_owned()
            });
            if matches!(
                only.as_str(),
                "bool"
                    | "i16"
                    | "i32"
                    | "i64"
                    | "f32"
                    | "f64"
                    | "String"
                    | "Vec"
                    | "Option"
                    | "Uuid"
                    | "Timestamp"
                    | "Date"
                    | "Time"
                    | "Value"
            ) {
                return Err(syn::Error::new(
                    self.span,
                    format!("relation target {only} is not a model type; expected target = Model"),
                ));
            }
        }
        Ok(path.clone())
    }
}

/// Sets an optional declaration argument, rejecting duplicates.
fn set_once<T>(slot: &mut Option<T>, value: T, arg: &RelationArg, key: &str) -> syn::Result<()> {
    if slot.is_some() {
        return Err(syn::Error::new(
            arg.span,
            format!("duplicate relation argument {key}"),
        ));
    }
    *slot = Some(value);
    Ok(())
}

/// Default relation name: `snake_case` target name, pluralized
/// for `has_many`. `target = Self` names after the model
/// itself (`Employee` has many `employees`).
fn default_name(kind: RelationKindDef, target: &Path, model_ident: &syn::Ident) -> String {
    let last = target
        .segments
        .last()
        .map_or_else(String::new, |s| strip_raw(&s.ident.to_string()).to_owned());
    let base = if last == "Self" {
        strip_raw(&model_ident.to_string()).to_owned()
    } else {
        last
    };
    let snake = snake_case(&base);
    if kind == RelationKindDef::HasMany {
        pluralize(&snake)
    } else {
        snake
    }
}

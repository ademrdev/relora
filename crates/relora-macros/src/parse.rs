//! Parsing and validation of `#[derive(Model)]` input.
//!
//! All user-facing derive errors originate here with spans pointing
//! at the offending attribute or field, so invalid models fail at
//! compile time with actionable messages.

use proc_macro2::Span;
use syn::punctuated::Punctuated;
use syn::{Data, DeriveInput, Expr, Fields, Lit, Meta, Path, Token, Type};

use crate::naming::{is_valid_ident, pluralize, screaming_snake_case, snake_case, strip_raw};
use crate::relation::{
    RelationDef, field_misuse_error, is_relation_key, parse_relation, validate_relations,
};
use crate::types::option_inner;
use crate::validate::validate_fields;

/// A parsed model struct.
pub(crate) struct ModelDef {
    /// Struct name.
    pub ident: syn::Ident,
    /// Struct visibility, reused for generated types.
    pub vis: syn::Visibility,
    /// Table name (explicit or pluralized struct name).
    pub table: String,
    /// Crate path for generated code (`::relora` by default).
    pub krate: Path,
    /// All fields, including skipped ones.
    pub fields: Vec<FieldDef>,
    /// Relation declarations, in declaration order.
    pub relations: Vec<RelationDef>,
}

/// Field attribute flags as a bit set.
#[derive(Clone, Copy, Default)]
pub(crate) struct Attrs(u16);

impl Attrs {
    /// `#[relora(primary_key)]`
    pub const PRIMARY_KEY: Self = Self(1 << 0);
    /// `#[relora(generated)]`
    pub const GENERATED: Self = Self(1 << 1);
    /// `#[relora(unique)]`
    pub const UNIQUE: Self = Self(1 << 2);
    /// `#[relora(default)]`
    pub const HAS_DEFAULT: Self = Self(1 << 3);
    /// `#[relora(created_at)]`
    pub const CREATED_AT: Self = Self(1 << 4);
    /// `#[relora(updated_at)]`
    pub const UPDATED_AT: Self = Self(1 << 5);
    /// `#[relora(soft_delete)]`
    pub const SOFT_DELETE: Self = Self(1 << 6);
    /// `#[relora(version)]`
    pub const VERSION: Self = Self(1 << 7);
    /// `#[relora(sensitive)]`
    pub const SENSITIVE: Self = Self(1 << 8);
    /// `#[relora(skip)]`
    pub const SKIP: Self = Self(1 << 9);
    /// `#[relora(text_enum)]`
    pub const IS_ENUM: Self = Self(1 << 10);

    /// Sets a flag.
    pub fn set(&mut self, flag: Self) {
        self.0 |= flag.0;
    }

    /// Returns `true` when the flag is set.
    pub fn has(self, flag: Self) -> bool {
        self.0 & flag.0 == flag.0
    }
}

/// A parsed model field.
pub(crate) struct FieldDef {
    /// Field name.
    pub ident: syn::Ident,
    /// Declared field visibility, reused for `NewX`/`UpdateX`
    /// fields so companions never widen access.
    pub vis: syn::Visibility,
    /// `true` when `column = "..."` was given explicitly.
    pub column_explicit: bool,
    /// Declared field type.
    pub ty: Type,
    /// Database column name.
    pub column: String,
    /// `Option<T>` inner type when nullable.
    pub nullable_inner: Option<Type>,
    /// Attribute flags.
    pub attrs: Attrs,
}

impl FieldDef {
    /// `#[relora(primary_key)]`
    pub fn primary_key(&self) -> bool {
        self.attrs.has(Attrs::PRIMARY_KEY)
    }

    /// `#[relora(generated)]`
    pub fn generated(&self) -> bool {
        self.attrs.has(Attrs::GENERATED)
    }

    /// `#[relora(unique)]`
    pub fn unique(&self) -> bool {
        self.attrs.has(Attrs::UNIQUE)
    }

    /// `#[relora(default)]`
    pub fn has_default(&self) -> bool {
        self.attrs.has(Attrs::HAS_DEFAULT)
    }

    /// `#[relora(created_at)]`
    pub fn created_at(&self) -> bool {
        self.attrs.has(Attrs::CREATED_AT)
    }

    /// `#[relora(updated_at)]`
    pub fn updated_at(&self) -> bool {
        self.attrs.has(Attrs::UPDATED_AT)
    }

    /// `#[relora(soft_delete)]`
    pub fn soft_delete(&self) -> bool {
        self.attrs.has(Attrs::SOFT_DELETE)
    }

    /// `#[relora(version)]`
    pub fn version(&self) -> bool {
        self.attrs.has(Attrs::VERSION)
    }

    /// `#[relora(sensitive)]`
    pub fn sensitive(&self) -> bool {
        self.attrs.has(Attrs::SENSITIVE)
    }

    /// `#[relora(skip)]`: not a column.
    pub fn skip(&self) -> bool {
        self.attrs.has(Attrs::SKIP)
    }

    /// `#[relora(text_enum)]`: text-enum field.
    pub fn is_enum(&self) -> bool {
        self.attrs.has(Attrs::IS_ENUM)
    }

    /// `true` when Relora manages the value.
    pub fn is_managed(&self) -> bool {
        self.generated()
            || self.created_at()
            || self.updated_at()
            || self.soft_delete()
            || self.version()
    }

    /// Column-constant name for this field.
    pub fn const_name(&self) -> syn::Ident {
        syn::Ident::new(
            &screaming_snake_case(&self.ident.to_string()),
            self.ident.span(),
        )
    }
}

/// Parses and validates a `#[derive(Model)]` struct.
///
/// # Errors
///
/// Returns a spanned [`syn::Error`] for any invalid model shape or
/// attribute combination.
pub(crate) fn parse_model(input: &DeriveInput) -> syn::Result<ModelDef> {
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &input.generics,
            "relora models cannot have generic parameters",
        ));
    }
    let Data::Struct(data) = &input.data else {
        return Err(syn::Error::new_spanned(
            input,
            "relora Model can only be derived for structs with named fields",
        ));
    };
    let Fields::Named(named) = &data.fields else {
        return Err(syn::Error::new_spanned(
            input,
            "relora Model can only be derived for structs with named fields",
        ));
    };

    let (table_attr, krate, relations) = parse_struct_attrs(input)?;
    let table =
        table_attr.unwrap_or_else(|| pluralize(&snake_case(strip_raw(&input.ident.to_string()))));
    if !is_valid_ident(&table) {
        return Err(syn::Error::new_spanned(
            &input.ident,
            format!(
                "invalid table name {table:?}: expected [A-Za-z_][A-Za-z0-9_]* \
                 up to 63 bytes; set #[relora(table = \"...\")]"
            ),
        ));
    }

    let mut fields = Vec::with_capacity(named.named.len());
    for field in &named.named {
        fields.push(parse_field(field)?);
    }
    validate_fields(&fields, input)?;
    validate_relations(&relations, &fields, &input.ident)?;

    Ok(ModelDef {
        ident: input.ident.clone(),
        vis: input.vis.clone(),
        table,
        krate,
        fields,
        relations,
    })
}

/// Parses struct-level `#[relora(...)]`: `table = "..."`,
/// `crate = "..."`, and relation declarations
/// (`has_many(...)` / `has_one(...)` / `belongs_to(...)`).
fn parse_struct_attrs(
    input: &DeriveInput,
) -> syn::Result<(Option<String>, Path, Vec<RelationDef>)> {
    let mut table: Option<String> = None;
    let mut krate: Option<Path> = None;
    let mut relations: Vec<RelationDef> = Vec::new();
    for attr in &input.attrs {
        if !attr.path().is_ident("relora") {
            continue;
        }
        for meta in parse_meta_list(attr)? {
            match &meta {
                Meta::NameValue(nv) if nv.path.is_ident("table") => {
                    if table.is_some() {
                        return Err(syn::Error::new_spanned(nv, "duplicate relora table"));
                    }
                    table = Some(string_value(nv)?);
                }
                Meta::NameValue(nv) if nv.path.is_ident("crate") => {
                    if krate.is_some() {
                        return Err(syn::Error::new_spanned(nv, "duplicate relora crate"));
                    }
                    let text = string_value(nv)?;
                    krate = Some(syn::parse_str::<Path>(&text).map_err(|_| {
                        syn::Error::new_spanned(nv, format!("invalid relora crate path {text:?}"))
                    })?);
                }
                Meta::List(list)
                    if list
                        .path
                        .get_ident()
                        .is_some_and(|ident| is_relation_key(&ident.to_string())) =>
                {
                    relations.push(parse_relation(&meta, &input.ident)?);
                }
                other if is_relation_key(&path_name(other.path())) => {
                    // Bare `has_many`, `has_many = Post`, or a
                    // stray foreign_key/target key: point at the
                    // declaration shape.
                    return Err(crate::relation::declaration_shape_error(other));
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "unknown relora attribute; expected table = \"...\", \
                         crate = \"...\", or a relation declaration \
                         has_many(...) / has_one(...) / belongs_to(...)",
                    ));
                }
            }
        }
    }
    let krate = match krate {
        Some(path) => path,
        None => syn::parse_str("::relora").map_err(|e| syn::Error::new(Span::call_site(), e))?,
    };
    Ok((table, krate, relations))
}

/// Parses one field and its `#[relora(...)]` attributes.
fn parse_field(field: &syn::Field) -> syn::Result<FieldDef> {
    let Some(ident) = &field.ident else {
        return Err(syn::Error::new_spanned(field, "model fields must be named"));
    };
    let mut def = FieldDef {
        ident: ident.clone(),
        vis: field.vis.clone(),
        column_explicit: false,
        ty: field.ty.clone(),
        column: strip_raw(&ident.to_string()).to_owned(),
        nullable_inner: option_inner(&field.ty),
        attrs: Attrs::default(),
    };
    let mut column_set = false;
    let mut seen_flags: Vec<String> = Vec::new();
    for attr in &field.attrs {
        if !attr.path().is_ident("relora") {
            continue;
        }
        for meta in parse_meta_list(attr)? {
            match &meta {
                Meta::Path(path) => {
                    // Multi-segment paths (`foo::primary_key`) are
                    // not relora attributes; reject rather than
                    // matching on the last segment.
                    if path.segments.len() != 1 || path.leading_colon.is_some() {
                        return Err(syn::Error::new_spanned(
                            &meta,
                            "unknown relora field attribute; expected a plain flag name",
                        ));
                    }
                    let flag_name = path_name(path);
                    if is_relation_key(&flag_name) {
                        return Err(field_misuse_error(&meta));
                    }
                    // `enum` and `text_enum` are the same flag.
                    let canonical = if flag_name == "enum" {
                        "text_enum".to_owned()
                    } else {
                        flag_name.clone()
                    };
                    if seen_flags.contains(&canonical) {
                        return Err(syn::Error::new_spanned(
                            &meta,
                            format!("duplicate relora attribute {canonical}"),
                        ));
                    }
                    seen_flags.push(canonical);
                    // `enum` is a keyword, so the text-enum flag is
                    // spelled `text_enum` (or `r#enum`).
                    match flag_name.as_str() {
                        "primary_key" => def.attrs.set(Attrs::PRIMARY_KEY),
                        "generated" => def.attrs.set(Attrs::GENERATED),
                        "unique" => def.attrs.set(Attrs::UNIQUE),
                        "default" => def.attrs.set(Attrs::HAS_DEFAULT),
                        "created_at" => def.attrs.set(Attrs::CREATED_AT),
                        "updated_at" => def.attrs.set(Attrs::UPDATED_AT),
                        "soft_delete" => def.attrs.set(Attrs::SOFT_DELETE),
                        "version" => def.attrs.set(Attrs::VERSION),
                        "sensitive" => def.attrs.set(Attrs::SENSITIVE),
                        "skip" => def.attrs.set(Attrs::SKIP),
                        "enum" | "text_enum" => def.attrs.set(Attrs::IS_ENUM),
                        _ => {
                            return Err(syn::Error::new_spanned(
                                &meta,
                                "unknown relora field attribute; expected one of primary_key, \
                                 generated, unique, column = \"...\", default, created_at, \
                                 updated_at, soft_delete, version, sensitive, skip, text_enum",
                            ));
                        }
                    }
                }
                Meta::NameValue(nv) if nv.path.is_ident("column") => {
                    if column_set {
                        return Err(syn::Error::new_spanned(nv, "duplicate relora column"));
                    }
                    column_set = true;
                    def.column_explicit = true;
                    def.column = string_value(nv)?;
                }
                other if is_relation_key(&path_name(other.path())) => {
                    return Err(field_misuse_error(other));
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        other,
                        "unknown relora field attribute; expected one of primary_key, \
                         generated, unique, column = \"...\", default, created_at, \
                         updated_at, soft_delete, version, sensitive, skip, text_enum",
                    ));
                }
            }
        }
    }
    if !def.skip() && !is_valid_ident(&def.column) {
        return Err(syn::Error::new_spanned(
            ident,
            format!(
                "invalid column name {:?}: expected [A-Za-z_][A-Za-z0-9_]* up to 63 bytes",
                def.column
            ),
        ));
    }
    Ok(def)
}

/// Last segment of a path as a string, with any `r#` prefix
/// stripped (so `r#enum` reads as `enum`).
fn path_name(path: &Path) -> String {
    path.segments.last().map_or_else(String::new, |segment| {
        strip_raw(&segment.ident.to_string()).to_owned()
    })
}

/// Splits `#[relora(...)]` into its comma-separated metas.
pub(crate) fn parse_meta_list(attr: &syn::Attribute) -> syn::Result<Vec<Meta>> {
    let metas = attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?;
    Ok(metas.into_iter().collect())
}

/// Extracts the string literal from `key = "..."`.
pub(crate) fn string_value(nv: &syn::MetaNameValue) -> syn::Result<String> {
    if let Expr::Lit(expr) = &nv.value
        && let Lit::Str(lit) = &expr.lit
    {
        return Ok(lit.value());
    }
    Err(syn::Error::new_spanned(
        nv,
        "expected a string literal value",
    ))
}

#[cfg(test)]
mod tests;

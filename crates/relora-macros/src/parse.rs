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
mod tests {
    use super::*;

    fn parse(src: &str) -> syn::Result<ModelDef> {
        let input: DeriveInput = syn::parse_str(src).unwrap();
        parse_model(&input)
    }

    fn err_message(src: &str) -> String {
        match parse(src) {
            Ok(_) => panic!("expected parse error for {src}"),
            Err(err) => err.to_string(),
        }
    }

    #[test]
    fn parses_full_model() {
        let model = parse(
            r#"
            #[relora(table = "app_users")]
            pub struct User {
                #[relora(primary_key, generated)]
                pub id: i64,
                #[relora(unique, column = "email_address")]
                pub email: String,
                pub nickname: Option<String>,
                #[relora(default)]
                pub age: i32,
                #[relora(created_at)]
                pub created_at: Timestamp,
                #[relora(skip)]
                pub cache: Vec<String>,
            }
            "#,
        )
        .unwrap();
        assert_eq!(model.table, "app_users");
        assert_eq!(model.fields.len(), 6);
        assert!(model.fields[0].primary_key() && model.fields[0].generated());
        assert_eq!(model.fields[1].column, "email_address");
        assert!(model.fields[2].nullable_inner.is_some());
        assert!(model.fields[5].skip());
    }

    #[test]
    fn default_table_name_pluralizes() {
        let model = parse("struct Category { #[relora(primary_key)] id: i64 }").unwrap();
        assert_eq!(model.table, "categories");
    }

    #[test]
    fn rejects_missing_and_composite_primary_keys() {
        assert!(err_message("struct A { id: i64 }").contains("exactly one"),);
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] a: i64, #[relora(primary_key)] b: i64 }"
            )
            .contains("single primary key")
        );
    }

    #[test]
    fn rejects_bad_shapes() {
        assert!(err_message("struct A(i64);").contains("named fields"));
        assert!(err_message("enum A { B }").contains("named fields"));
        assert!(
            err_message("struct A<T> { #[relora(primary_key)] id: i64, x: T }").contains("generic")
        );
    }

    #[test]
    fn rejects_path_attrs_duplicates_and_long_names() {
        // Multi-segment path attributes are not relora flags.
        assert!(
            err_message("struct A { #[relora(foo::primary_key)] id: i64 }")
                .contains("unknown relora field attribute")
        );
        assert!(
            err_message("struct A { #[relora(::primary_key)] id: i64 }")
                .contains("unknown relora field attribute")
        );
        // Duplicate flags, including across separate attributes
        // and the enum/text_enum alias pair.
        assert!(
            err_message("struct A { #[relora(primary_key, primary_key)] id: i64 }")
                .contains("duplicate relora attribute")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, \
                 #[relora(unique)] #[relora(unique)] email: String }"
            )
            .contains("duplicate relora attribute")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, \
                 #[relora(text_enum, r#enum)] status: Status }"
            )
            .contains("duplicate relora attribute")
        );
        // Identifiers over 63 bytes are rejected at derive time.
        let long_table = "a".repeat(64);
        assert!(
            err_message(&format!(
                "#[relora(table = \"{long_table}\")] struct A {{ #[relora(primary_key)] id: i64 }}"
            ))
            .contains("63 bytes")
        );
        let long_column = "b".repeat(64);
        assert!(
            err_message(&format!(
                "struct A {{ #[relora(primary_key)] id: i64, \
                 #[relora(column = \"{long_column}\")] x: i64 }}"
            ))
            .contains("63 bytes")
        );
        let long_field = "c".repeat(64);
        assert!(
            err_message(&format!(
                "struct A {{ #[relora(primary_key)] id: i64, {long_field}: i64 }}"
            ))
            .contains("63 bytes")
        );
    }

    #[test]
    fn rejects_non_timestamp_temporal_types() {
        // Civil/zoned datetimes (and in Option/Vec) are
        // rejected: only jiff::Timestamp maps to TIMESTAMPTZ.
        for src in [
            "struct A { #[relora(primary_key)] id: i64, at: DateTime }",
            "struct A { #[relora(primary_key)] id: i64, at: Option<jiff::civil::DateTime> }",
            "struct A { #[relora(primary_key)] id: i64, at: Vec<civil::DateTime> }",
            "struct A { #[relora(primary_key)] id: i64, at: jiff::ZonedDateTime }",
            "struct A { #[relora(primary_key)] id: i64, at: Option<Vec<ZonedDateTime>> }",
            "struct A { #[relora(primary_key)] id: i64, #[relora(created_at)] at: DateTime }",
            "struct A { #[relora(primary_key)] id: i64, #[relora(soft_delete)] at: Option<DateTime> }",
        ] {
            assert!(
                err_message(src).contains("jiff::Timestamp"),
                "{src}: {}",
                err_message(src)
            );
        }
        // Legacy naive names point at their jiff replacements.
        for (src, needle) in [
            (
                "struct A { #[relora(primary_key)] id: i64, x: NaiveDate }",
                "jiff::civil::Date",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: Vec<NaiveTime> }",
                "jiff::civil::Time",
            ),
        ] {
            assert!(
                err_message(src).contains(needle),
                "{src}: {}",
                err_message(src)
            );
        }
    }

    #[test]
    fn rejects_unsupported_field_types() {
        // Nested Option.
        assert!(
            err_message("struct A { #[relora(primary_key)] id: i64, x: Option<Option<i64>> }")
                .contains("Option<Option<T>>")
        );
        assert!(
            err_message("struct A { #[relora(primary_key)] id: i64, x: Vec<Option<Option<i64>>> }")
                .contains("Vec<Option<Option<T>>>")
        );
        // text_enum on Vec<T> / Option<Vec<T>>.
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, #[relora(text_enum)] s: Vec<Status> }"
            )
            .contains("text_enum cannot be used on Vec<T>")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, #[relora(text_enum)] s: Option<Vec<Status>> }"
            )
            .contains("text_enum cannot be used on Vec<T>")
        );
        // Detectably unsupported types get a clear derive error.
        for (src, needle) in [
            (
                "struct A { #[relora(primary_key)] id: i64, x: u32 }",
                "unsupported field type u32",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: u8 }",
                "unsupported field type u8",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: NaiveDateTime }",
                "naive datetimes are not supported",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: Vec<u32> }",
                "unsupported array element type u32",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: Vec<Vec<i64>> }",
                "nested arrays",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: HashMap<String, i64> }",
                "HashMap",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: &'static str }",
                "unsupported field type",
            ),
            (
                "struct A { #[relora(primary_key)] id: i64, x: [u8; 4] }",
                "unsupported field type",
            ),
        ] {
            assert!(
                err_message(src).contains(needle),
                "{src}: {}",
                err_message(src)
            );
        }
        // Supported shapes still parse: BYTEA/BYTEA[], arrays of
        // nullable scalars, custom types, skip with any type.
        for src in [
            "struct A { #[relora(primary_key)] id: i64, x: Vec<u8>, y: Vec<Option<u8>> }",
            "struct A { #[relora(primary_key)] id: i64, x: Option<Vec<Option<String>>> }",
            "struct A { #[relora(primary_key)] id: i64, x: MyCustom, y: Vec<MyCustom> }",
            "struct A { #[relora(primary_key)] id: i64, x: foo::String }",
            // known_unsupported is exact-path only: custom types
            // sharing a last segment with std types are allowed.
            "struct A { #[relora(primary_key)] id: i64, x: my::Duration, y: my::Box, z: Vec<my::Decimal> }",
            "struct A { #[relora(primary_key)] id: i64, x: my::HashMap }",
            "struct A { #[relora(primary_key)] id: i64, #[relora(skip)] x: HashMap<String, i64> }",
            "struct A { #[relora(primary_key)] id: i64, #[relora(text_enum)] s: Option<Status> }",
        ] {
            assert!(parse(src).is_ok(), "{src}");
        }
    }

    #[test]
    fn rejects_bad_attributes_and_types() {
        assert!(
            err_message("struct A { #[relora(primary_key, bogus)] id: i64 }")
                .contains("unknown relora field attribute")
        );
        assert!(
            err_message("#[relora(bogus = \"x\")] struct A { #[relora(primary_key)] id: i64 }")
                .contains("unknown relora attribute")
        );
        assert!(
            err_message("struct A { #[relora(primary_key)] id: Option<i64> }")
                .contains("cannot be Option")
        );
        assert!(
            err_message("struct A { #[relora(primary_key)] id: f64 }").contains("primary key type")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, #[relora(version)] v: String }"
            )
            .contains("version field")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, #[relora(soft_delete)] d: i64 }"
            )
            .contains("soft_delete field")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, #[relora(column = \"id\")] other: i64 }"
            )
            .contains("duplicate column")
        );
        assert!(
            err_message("struct A { #[relora(primary_key, generated, default)] id: i64 }")
                .contains("mutually exclusive")
        );
        // skip combines with nothing, including sensitive/column.
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, #[relora(skip, sensitive)] x: String }"
            )
            .contains("skip cannot be combined")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, \
                 #[relora(skip, column = \"x\")] y: String }"
            )
            .contains("skip cannot be combined")
        );
        // unique on managed fields is rejected.
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, \
                 #[relora(unique, created_at)] created_at: Timestamp }"
            )
            .contains("unique cannot be combined with managed")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, \
                 #[relora(unique, generated)] code: i64 }"
            )
            .contains("unique cannot be combined with managed")
        );
        // created_at/updated_at cannot be Option.
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, \
                 #[relora(created_at)] created_at: Option<Timestamp> }"
            )
            .contains("not Option")
        );
        assert!(
            err_message(
                "struct A { #[relora(primary_key)] id: i64, \
                 #[relora(updated_at)] updated_at: Option<Timestamp> }"
            )
            .contains("not Option")
        );
    }
    #[test]
    fn rejects_generated_managed_and_canonical_std_paths() {
        // Canonical std paths of unsupported types are rejected.
        for src in [
            "struct A { #[relora(primary_key)] id: i64, x: std::time::Duration }",
            "struct A { #[relora(primary_key)] id: i64, x: std::collections::HashMap<String, i64> }",
            "struct A { #[relora(primary_key)] id: i64, x: Vec<std::boxed::Box<i64>> }",
        ] {
            assert!(
                err_message(src).contains("unsupported"),
                "{src}: {}",
                err_message(src)
            );
        }
        // generated cannot combine with managed lifecycle attrs.
        for src in [
            "struct A { #[relora(primary_key)] id: i64, #[relora(generated, created_at)] at: Timestamp }",
            "struct A { #[relora(primary_key)] id: i64, #[relora(generated, updated_at)] at: Timestamp }",
            "struct A { #[relora(primary_key)] id: i64, #[relora(generated, soft_delete)] at: Option<Timestamp> }",
            "struct A { #[relora(primary_key)] id: i64, #[relora(generated, version)] v: i64 }",
        ] {
            assert!(
                err_message(src).contains("generated cannot be combined with managed"),
                "{src}: {}",
                err_message(src)
            );
        }
    }
}

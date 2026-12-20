//! Cross-field and per-field validation of parsed models.

use crate::naming::screaming_snake_case;
use syn::{DeriveInput, Type};

use crate::parse::FieldDef;
use crate::types::{
    is_datetime_like, is_timestamp, is_u8, is_zoned_like, option_inner, path_segments, scalar_kind,
    vec_inner,
};

/// Cross-field validation: exactly one primary key, no duplicate
/// columns or constants, compatible attribute/type combinations.
pub(crate) fn validate_fields(fields: &[FieldDef], input: &DeriveInput) -> syn::Result<()> {
    let columns: Vec<&FieldDef> = fields.iter().filter(|f| !f.skip()).collect();

    let pks: Vec<&&FieldDef> = columns.iter().filter(|f| f.primary_key()).collect();
    match pks.len() {
        0 => {
            return Err(syn::Error::new_spanned(
                input,
                "relora model needs exactly one #[relora(primary_key)] field",
            ));
        }
        1 => {}
        _ => {
            return Err(syn::Error::new_spanned(
                &pks[1].ident,
                "relora v1 supports a single primary key; composite keys are not supported",
            ));
        }
    }

    for (i, field) in columns.iter().enumerate() {
        if columns[..i].iter().any(|seen| seen.column == field.column) {
            return Err(syn::Error::new_spanned(
                &field.ident,
                format!("duplicate column name {:?}", field.column),
            ));
        }
        let const_name = screaming_snake_case(&field.ident.to_string());
        if const_name == "TABLE" || const_name == "RELATIONS" {
            return Err(syn::Error::new_spanned(
                &field.ident,
                format!(
                    "column constant {const_name} would shadow Model::{const_name}; rename the field (the column name can stay with #[relora(column = \"...\")])"
                ),
            ));
        }
        if columns[..i]
            .iter()
            .any(|seen| screaming_snake_case(&seen.ident.to_string()) == const_name)
        {
            return Err(syn::Error::new_spanned(
                &field.ident,
                format!("column constant {const_name} collides with another field"),
            ));
        }
        validate_field(field)?;
    }

    for field in fields.iter().filter(|f| f.skip()) {
        validate_field(field)?;
    }

    for (flag, label) in [
        (
            fields.iter().filter(|f| f.created_at()).count(),
            "created_at",
        ),
        (
            fields.iter().filter(|f| f.updated_at()).count(),
            "updated_at",
        ),
        (
            fields.iter().filter(|f| f.soft_delete()).count(),
            "soft_delete",
        ),
        (fields.iter().filter(|f| f.version()).count(), "version"),
    ] {
        if flag > 1 {
            return Err(syn::Error::new_spanned(
                input,
                format!("relora model can have at most one {label} field"),
            ));
        }
    }
    Ok(())
}

/// Per-field attribute/type compatibility.
fn validate_field(field: &FieldDef) -> syn::Result<()> {
    let err = |message: &str| syn::Error::new_spanned(&field.ident, message.to_owned());
    if field.skip() {
        if field.primary_key()
            || field.generated()
            || field.unique()
            || field.has_default()
            || field.is_managed()
            || field.is_enum()
            || field.sensitive()
            || field.column_explicit
        {
            return Err(err("skip cannot be combined with other relora attributes"));
        }
        return Ok(());
    }
    let managed_kinds = [
        field.created_at(),
        field.updated_at(),
        field.soft_delete(),
        field.version(),
    ]
    .iter()
    .filter(|set| **set)
    .count();
    if managed_kinds > 1 {
        return Err(err(
            "a field can be only one of created_at, updated_at, soft_delete, version",
        ));
    }
    if field.generated() && field.has_default() {
        return Err(err("generated and default are mutually exclusive"));
    }
    if field.generated() && managed_kinds > 0 {
        // A database-generated column cannot also be a Relora-
        // managed lifecycle column: save/upsert would both skip
        // it as generated and bump/stamp it as managed.
        return Err(err("generated cannot be combined with managed attributes \
             (created_at, updated_at, soft_delete, version)"));
    }
    if field.unique() && field.is_managed() {
        return Err(err("unique cannot be combined with managed attributes \
             (generated, created_at, updated_at, soft_delete, version)"));
    }
    if field.is_enum() && (field.is_managed() || field.has_default()) {
        return Err(err(
            "text_enum cannot be combined with managed or default attributes",
        ));
    }
    validate_primary_key(field, managed_kinds)?;
    if field.is_managed() && field.has_default() && !field.generated() {
        // Managed timestamps/version are set by Relora, not defaults.
        if managed_kinds > 0 {
            return Err(err("managed fields cannot also be default"));
        }
    }
    if field.version()
        && !(field.nullable_inner.is_none()
            && matches!(scalar_kind(&field.ty), Some("I16" | "I32" | "I64")))
    {
        return Err(err("version field must be i16, i32, or i64 (not Option)"));
    }
    if field.soft_delete() && !field.nullable_inner.as_ref().is_some_and(is_timestamp) {
        return Err(err("soft_delete field must be Option<jiff::Timestamp>"));
    }
    if field.created_at() || field.updated_at() {
        if field.nullable_inner.is_some() {
            return Err(err(
                "created_at/updated_at field must be jiff::Timestamp, not Option<jiff::Timestamp>",
            ));
        }
        if !is_timestamp(&field.ty) {
            return Err(err("created_at/updated_at field must be jiff::Timestamp"));
        }
    }
    validate_field_type(field)
}

/// Supported field types, for error messages.
const SUPPORTED: &str = "supported types are bool, i16, i32, i64, f32, f64, String, Vec<u8> (BYTEA), Vec<Option<u8>> (BYTEA[]), Uuid, jiff::Timestamp (TIMESTAMPTZ), jiff::civil::Date (DATE), jiff::civil::Time (TIME), serde_json::Value, Vec<T>/Vec<Option<T>> arrays of those scalars, Option<T> for nullable columns, and #[relora(text_enum)] enums";

/// Per-field type validation: rejects shapes that are detectably
/// unsupported with a clear derive error instead of an obscure
/// trait-bound failure in generated code. Genuinely custom types
/// (which may implement `IntoValue`/`FromValue`/`ArrayElement`
/// themselves) are allowed and record `ColumnType::Unknown`.
fn validate_field_type(field: &FieldDef) -> syn::Result<()> {
    let err = |message: String| syn::Error::new_spanned(&field.ident, message);
    // Option<Option<T>> has no column meaning (NULL vs NULL).
    if let Some(inner) = &field.nullable_inner
        && option_inner(inner).is_some()
    {
        return Err(err(format!(
            "Option<Option<T>> is not supported; use Option<T> for a nullable column ({SUPPORTED})"
        )));
    }
    let inner = field.nullable_inner.as_ref().unwrap_or(&field.ty);
    if field.is_enum() {
        if vec_inner(inner).is_some() {
            return Err(err(
                "text_enum cannot be used on Vec<T>: arrays of text enums are not supported; store a single enum, or a Vec<String> of variant names"
                    .to_owned(),
            ));
        }
        if scalar_kind(inner).is_some() || is_u8(inner) || known_unsupported(inner).is_some() {
            return Err(err(format!(
                "text_enum field must be an enum type deriving TextEnum ({SUPPORTED})"
            )));
        }
        return Ok(());
    }
    validate_supported(field, inner)
}

/// Validates a non-`Option`, non-enum field type.
fn validate_supported(field: &FieldDef, ty: &Type) -> syn::Result<()> {
    let err = |message: String| syn::Error::new_spanned(&field.ident, message);
    if scalar_kind(ty).is_some() {
        return Ok(());
    }
    if let Some(message) = temporal_guidance(ty) {
        return Err(err(format!("{message} ({SUPPORTED})")));
    }
    if let Some(element) = vec_inner(ty) {
        return validate_array_element(field, &element);
    }
    if let Some(name) = known_unsupported(ty) {
        return Err(err(format!("unsupported field type {name} ({SUPPORTED})")));
    }
    if !matches!(ty, Type::Path(_)) {
        return Err(err(format!(
            "unsupported field type: references, tuples, and fixed arrays have no column mapping ({SUPPORTED})"
        )));
    }
    // Custom type: may implement IntoValue/FromValue itself.
    Ok(())
}

/// Validates one `Vec<T>` element type.
fn validate_array_element(field: &FieldDef, element: &Type) -> syn::Result<()> {
    let err = |message: String| syn::Error::new_spanned(&field.ident, message);
    if is_u8(element) || scalar_kind(element).is_some() {
        return Ok(());
    }
    if let Some(inner) = option_inner(element) {
        if option_inner(&inner).is_some() {
            return Err(err(format!(
                "Vec<Option<Option<T>>> is not supported; use Vec<Option<T>> for nullable elements ({SUPPORTED})"
            )));
        }
        if is_u8(&inner) || scalar_kind(&inner).is_some() {
            return Ok(());
        }
        if let Some(message) = temporal_guidance(&inner) {
            return Err(err(format!("{message} ({SUPPORTED})")));
        }
        if vec_inner(&inner).is_some() {
            return Err(err(format!(
                "nested arrays Vec<Option<Vec<T>>> are not supported ({SUPPORTED})"
            )));
        }
        if let Some(name) = known_unsupported(&inner) {
            return Err(err(format!(
                "unsupported array element type {name} ({SUPPORTED})"
            )));
        }
        return Ok(()); // custom ArrayElement type
    }
    if let Some(message) = temporal_guidance(element) {
        return Err(err(format!("{message} ({SUPPORTED})")));
    }
    if vec_inner(element).is_some() {
        return Err(err(format!(
            "nested arrays Vec<Vec<T>> are not supported ({SUPPORTED})"
        )));
    }
    if let Some(name) = known_unsupported(element) {
        return Err(err(format!(
            "unsupported array element type {name} ({SUPPORTED})"
        )));
    }
    if !matches!(element, Type::Path(_)) {
        return Err(err(format!("unsupported array element type ({SUPPORTED})")));
    }
    Ok(()) // custom ArrayElement type
}

/// Guidance for date/time types that look temporal but have no
/// column mapping, or `None` for other types. A civil
/// `DateTime` is not an instant (no zone/offset), a zoned
/// datetime carries a zone Relora does not store, and the
/// legacy naive names predate the jiff types.
fn temporal_guidance(ty: &Type) -> Option<&'static str> {
    if is_zoned_like(ty) {
        return Some(
            "zoned datetimes are not supported for timestamps; convert to jiff::Timestamp first (for example with .timestamp())",
        );
    }
    if is_datetime_like(ty) {
        return Some(
            "civil DateTime has no time zone or offset and is not an instant; use jiff::Timestamp for TIMESTAMPTZ columns",
        );
    }
    match crate::types::last_segment_name(ty).as_deref() {
        Some("NaiveDateTime") => {
            Some("naive datetimes are not supported; use jiff::Timestamp for TIMESTAMPTZ columns")
        }
        Some("NaiveDate") => Some("use jiff::civil::Date for DATE columns"),
        Some("NaiveTime") => Some("use jiff::civil::Time for TIME columns"),
        _ => None,
    }
}

/// Canonical qualified paths of detectably unsupported types
/// (exact segment lists; see [`known_unsupported`]).
const QUALIFIED_UNSUPPORTED: &[&[&str]] = &[
    &["jiff", "civil", "DateTime"],
    &["civil", "DateTime"],
    &["jiff", "ZonedDateTime"],
    &["jiff", "tz", "TimeZone"],
    &["rust_decimal", "Decimal"],
    &["bigdecimal", "BigDecimal"],
    &["std", "boxed", "Box"],
    &["alloc", "boxed", "Box"],
    &["std", "rc", "Rc"],
    &["alloc", "rc", "Rc"],
    &["std", "sync", "Arc"],
    &["alloc", "sync", "Arc"],
    &["std", "cell", "Cell"],
    &["core", "cell", "Cell"],
    &["std", "cell", "RefCell"],
    &["core", "cell", "RefCell"],
    &["std", "collections", "HashMap"],
    &["std", "collections", "BTreeMap"],
    &["alloc", "collections", "BTreeMap"],
    &["std", "collections", "HashSet"],
    &["std", "collections", "BTreeSet"],
    &["alloc", "collections", "BTreeSet"],
    &["std", "collections", "VecDeque"],
    &["alloc", "collections", "VecDeque"],
    &["std", "collections", "LinkedList"],
    &["alloc", "collections", "LinkedList"],
    &["std", "collections", "BinaryHeap"],
    &["alloc", "collections", "BinaryHeap"],
    &["std", "borrow", "Cow"],
    &["alloc", "borrow", "Cow"],
    &["std", "path", "PathBuf"],
    &["std", "path", "Path"],
    &["std", "time", "Duration"],
    &["core", "time", "Duration"],
    &["std", "time", "SystemTime"],
    &["std", "time", "Instant"],
    &["std", "net", "IpAddr"],
    &["core", "net", "IpAddr"],
    &["std", "net", "SocketAddr"],
    &["core", "net", "SocketAddr"],
];

/// Types that are detectably not column types (no `IntoValue` /
/// `FromValue` / `ArrayElement` implementation can exist for
/// these foreign types in user code, by the orphan rule — except
/// via a newtype, which is then a custom type).
///
/// Recognition is by *exact known path*, like `scalar_kind`: a
/// user type `my::Duration` or `my::Box` is a custom type, never
/// rejected for sharing a last segment with a standard type. The
/// bare name counts (the overwhelmingly common import, as with
/// bare `Value` for JSON), as do the canonical `std`/`core`/
/// `alloc` paths and the well-known crate paths for
/// civil `DateTime`/`Decimal`.
fn known_unsupported(ty: &Type) -> Option<String> {
    let segments = path_segments(ty)?;
    let path: Vec<&str> = segments.iter().map(String::as_str).collect();
    // Bare name: primitives with no column mapping (which cannot
    // be shadowed by a qualified path) plus the common imports.
    let bare = path.len() == 1
        && matches!(
            path[0],
            "u8" | "u16"
                | "u32"
                | "u64"
                | "u128"
                | "usize"
                | "i8"
                | "i128"
                | "isize"
                | "char"
                | "str"
                | "NaiveDateTime"
                | "NaiveDate"
                | "NaiveTime"
                | "Decimal"
                | "Box"
                | "Rc"
                | "Arc"
                | "Cell"
                | "RefCell"
                | "HashMap"
                | "BTreeMap"
                | "HashSet"
                | "BTreeSet"
                | "VecDeque"
                | "LinkedList"
                | "BinaryHeap"
                | "Cow"
                | "PathBuf"
                | "Path"
                | "Duration"
                | "SystemTime"
                | "Instant"
                | "IpAddr"
                | "SocketAddr"
        );
    let qualified = QUALIFIED_UNSUPPORTED.contains(&path.as_slice());
    (bare || qualified).then(|| segments.last().cloned().unwrap_or_default())
}

/// Primary-key attribute/type compatibility.
fn validate_primary_key(field: &FieldDef, managed_kinds: usize) -> syn::Result<()> {
    let err = |message: &str| syn::Error::new_spanned(&field.ident, message.to_owned());
    if !field.primary_key() {
        return Ok(());
    }
    if field.nullable_inner.is_some() {
        return Err(err("primary key cannot be Option<T>"));
    }
    if field.is_enum() {
        return Err(err("primary key cannot be a text enum"));
    }
    if field.unique() {
        return Err(err("primary key is already unique; remove unique"));
    }
    if field.has_default() {
        return Err(err(
            "primary key cannot have default; use generated for database-generated keys",
        ));
    }
    if managed_kinds > 0 {
        return Err(err(
            "primary key cannot be a managed timestamp/version field",
        ));
    }
    match scalar_kind(&field.ty) {
        Some("I16" | "I32" | "I64" | "Text" | "Uuid") => {}
        _ => {
            return Err(err(
                "primary key type must be i16, i32, i64, String, or Uuid",
            ));
        }
    }
    Ok(())
}

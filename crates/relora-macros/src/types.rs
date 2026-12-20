//! Syntactic type inspection helpers for the derive macros.
//!
//! Recognition is by *exact known path*, not last segment: a
//! user type `foo::String` or `foo::Value` is a custom type
//! (recorded as `ColumnType::Unknown`), never silently treated
//! as the standard/serde type. The one deliberate exception is
//! bare `Value`, which is treated as `serde_json::Value` (the
//! overwhelmingly common import); write `serde_json::Value` to
//! be explicit, and note a custom type literally named `Value`
//! imported bare would be recorded as JSONB metadata — qualify
//! it (`my::Value`) to avoid that.

use syn::{GenericArgument, Type};

use crate::naming::strip_raw;

/// Path segments of a plain path type (`std::vec::Vec` ->
/// `["std", "vec", "Vec"]`), or `None` for non-path types and
/// qualified-self paths.
pub(crate) fn path_segments(ty: &Type) -> Option<Vec<String>> {
    let Type::Path(path) = ty else { return None };
    if path.qself.is_some() {
        return None;
    }
    Some(
        path.path
            .segments
            .iter()
            .map(|segment| strip_raw(&segment.ident.to_string()).to_owned())
            .collect(),
    )
}

/// `true` when `ty`'s path is exactly one of `alternatives`.
fn is_exact_path(ty: &Type, alternatives: &[&[&str]]) -> bool {
    let Some(segments) = path_segments(ty) else {
        return false;
    };
    alternatives
        .iter()
        .any(|alt| segments.iter().map(String::as_str).collect::<Vec<_>>() == *alt)
}

/// Type arguments of the last path segment.
fn type_arguments(ty: &Type) -> Vec<Type> {
    let Type::Path(path) = ty else {
        return Vec::new();
    };
    let Some(segment) = path.path.segments.last() else {
        return Vec::new();
    };
    let syn::PathArguments::AngleBracketed(args) = &segment.arguments else {
        return Vec::new();
    };
    args.args
        .iter()
        .filter_map(|arg| match arg {
            GenericArgument::Type(inner) => Some(inner.clone()),
            _ => None,
        })
        .collect()
}

/// `true` when the type carries any generic arguments.
fn has_arguments(ty: &Type) -> bool {
    let Type::Path(path) = ty else { return false };
    path.path
        .segments
        .last()
        .is_some_and(|segment| !matches!(segment.arguments, syn::PathArguments::None))
}

/// Returns `T` for exact `Option<T>` field types (bare or
/// `std::option::Option` / `core::option::Option`).
pub(crate) fn option_inner(ty: &Type) -> Option<Type> {
    if !is_exact_path(
        ty,
        &[
            &["Option"],
            &["std", "option", "Option"],
            &["core", "option", "Option"],
        ],
    ) {
        return None;
    }
    match type_arguments(ty).as_slice() {
        [inner] => Some(inner.clone()),
        _ => None,
    }
}

/// Returns `T` for exact `Vec<T>` field types (bare or
/// `std::vec::Vec` / `alloc::vec::Vec`).
pub(crate) fn vec_inner(ty: &Type) -> Option<Type> {
    if !is_exact_path(
        ty,
        &[&["Vec"], &["std", "vec", "Vec"], &["alloc", "vec", "Vec"]],
    ) {
        return None;
    }
    match type_arguments(ty).as_slice() {
        [inner] => Some(inner.clone()),
        _ => None,
    }
}

/// Last path segment name of a type (`Vec` for `Vec<u8>`,
/// `DateTime` for `chrono::DateTime<Utc>`).
pub(crate) fn last_segment_name(ty: &Type) -> Option<String> {
    path_segments(ty)?.pop()
}

/// `true` for bare `u8` (bytea element / `Vec<u8>` bytea).
pub(crate) fn is_u8(ty: &Type) -> bool {
    is_exact_path(ty, &[&["u8"]]) && !has_arguments(ty)
}

/// `true` when the last segment is `DateTime` (bare, `chrono::`,
/// or a re-export), regardless of its generic argument.
pub(crate) fn is_datetime_like(ty: &Type) -> bool {
    last_segment_name(ty).as_deref() == Some("DateTime")
}

/// `true` for `DateTime<Utc>` with an exact `DateTime` path
/// (bare or `chrono::DateTime`) and an exact `Utc` argument
/// (bare or `chrono::Utc`).
pub(crate) fn is_datetime_utc(ty: &Type) -> bool {
    if !is_exact_path(ty, &[&["DateTime"], &["chrono", "DateTime"]]) {
        return false;
    }
    match type_arguments(ty).as_slice() {
        [arg] => is_exact_path(arg, &[&["Utc"], &["chrono", "Utc"]]) && !has_arguments(arg),
        _ => false,
    }
}

/// `ColumnType`/`ArrayElementType` variant name for a scalar type
/// recognized by exact known path, or `None` for custom types.
///
/// Bare `Value` is treated as `serde_json::Value` (see module
/// docs); `foo::Value` is custom. `u8` is not a scalar column
/// type and returns `None` here — array handling maps it to
/// `Bytes` explicitly.
pub(crate) fn scalar_kind(ty: &Type) -> Option<&'static str> {
    if has_arguments(ty) {
        // Only DateTime<Utc> carries an argument among scalars.
        return is_datetime_utc(ty).then_some("Timestamp");
    }
    let segments = path_segments(ty)?;
    let path: Vec<&str> = segments.iter().map(String::as_str).collect();
    Some(match path.as_slice() {
        ["bool"] => "Bool",
        ["i16"] => "I16",
        ["i32"] => "I32",
        ["i64"] => "I64",
        ["f32"] => "F32",
        ["f64"] => "F64",
        ["String"] | ["std" | "alloc", "string", "String"] => "Text",
        ["Uuid"] | ["uuid", "Uuid"] => "Uuid",
        ["NaiveDate"] | ["chrono", "NaiveDate"] => "Date",
        ["NaiveTime"] | ["chrono", "NaiveTime"] => "Time",
        ["Value"] | ["serde_json", "Value"] => "Json",
        _ => return None,
    })
}

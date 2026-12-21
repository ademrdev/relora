//! Canonical key matching for relation loading.
//!
//! Key columns need not share an exact Rust type across a
//! relation (`i32` foreign key, `i64` referenced column, or
//! even `i64` against `f64`): Postgres compares them in the
//! `IN` list under its own cross-type rules, so grouping
//! fetched rows back to parents must canonicalize keys the
//! same way — otherwise a row Postgres matched would be
//! silently dropped during grouping. [`CanonicalKey`] is that
//! canonical form: hashable and exactly comparable, so
//! deduplication and grouping are hash-map operations, never
//! quadratic scans.
//!
//! Normalization, mirroring Postgres comparison semantics:
//!
//! - Integers and floats compare numerically: `1` (any integer
//!   width) equals `1.0` (`f32` or `f64`), `-0.0` equals `0.0`,
//!   and NaN equals NaN (as in Postgres float comparison).
//!   The conversion Postgres applies depends on the *pair* of
//!   key types, so canonicalization takes both declared types:
//!   whenever either side is a float (`FLOAT4` or `FLOAT8`),
//!   Postgres compares in `float8` — an `f32` widens exactly
//!   and an integer converts to `f64`. That conversion is
//!   exact for `i16`/`i32` (so an integer parent key of
//!   16777217 does *not* match a `FLOAT4` key of 16777216, in
//!   either direction) and lossy only for `i64` beyond 2^53
//!   (a parent key of 2^53+1 therefore groups with a fetched
//!   `float8` — or `float4` — key of 2^53, and a float parent
//!   key of 2^53 groups with a fetched `i64` key of 2^53+1,
//!   exactly as Postgres matched them). Integer-against-
//!   integer keys compare exactly. Finite values then
//!   canonicalize to an exact rational (odd mantissa ×
//!   2^exponent), so no precision is lost beyond what
//!   Postgres itself loses.
//! - `TIMESTAMPTZ` / `TIME` keys floor to microsecond
//!   precision, the precision Postgres stores and compares at:
//!   a parent key carrying sub-microsecond nanoseconds (bound
//!   values are floored on encode) groups with the fetched
//!   microsecond value.
//! - `JSONB` keys canonicalize deeply: object key order is
//!   ignored and numbers compare numerically at every depth
//!   (`{"a": 1}` equals `{"a": 1.0}`), as in Postgres `jsonb`
//!   equality. One representation limit: Postgres `jsonb`
//!   numbers are arbitrary-precision `numeric`, while
//!   `serde_json::Number` (without arbitrary precision) holds
//!   only `i64`/`u64`/`f64`, so a JSONB key number that is
//!   neither an in-range integer nor exactly representable in
//!   `f64` (for example `1.00000000000000001`) is rounded to
//!   `f64` on decode/bind and cannot be distinguished from
//!   the rounded value during grouping.
//! - Array keys canonicalize element-wise under the same rules
//!   (float arrays containing NaN group together; NULL elements
//!   are equal to NULL elements, as in Postgres array equality).
//! - Text keys canonicalize as the exact string. Postgres can
//!   compare text more loosely than that: `BPCHAR` (`char(n)`)
//!   equality ignores trailing spaces (`'x' = 'x  '::char(3)`),
//!   and a nondeterministic collation can equate distinct
//!   strings (for example case-insensitively). Grouping does
//!   not reproduce either, so a row Postgres matched only
//!   under `BPCHAR`/collation equality is reported as an
//!   unmatched-row error by the loader rather than dropped —
//!   see `relation_load`. The same error covers any other
//!   fetched row whose key matches no parent (for example a
//!   custom executor returning rows outside the `IN` list).
//!   Avoid `char(n)` and nondeterministic-collation columns as
//!   relation keys, or store the key exactly as parents hold
//!   it (including `BPCHAR` blank padding).
//!
//! On SQLite the comparison rules differ, and canonicalization
//! follows them instead ([`CanonicalKey::new`] takes the
//! executor's dialect):
//!
//! - `TIMESTAMPTZ`/`TIME` keys keep full nanosecond precision
//!   (SQLite stores the fixed-width text Relora binds; there is
//!   no microsecond flooring, so parents differing only below a
//!   microsecond stay distinct).
//! - `bool` is the integer 0/1, so a `bool` key matches an
//!   integer key of 0/1 and vice versa (Postgres keeps them
//!   distinct).
//! - Integers and floats compare exactly (SQLite's
//!   integer/real comparison does not round through `f64`), so
//!   2^53+1 does not group with 2^53.0.
//! - Cross-storage spellings canonicalize by the declared type
//!   pair: a text key that spells a UUID/timestamp/date/time/
//!   number matches the typed key on the other side (any UUID
//!   spelling — upper-case, braced, unhyphenated — parses to
//!   the same UUID; see the `relora-sqlite` docs for the
//!   storage-spelling rules this relies on).
//! - JSON keys compare as exact serialized text (SQLite JSON
//!   equality is text equality): `{"a":1}` and `{"a":1.0}` are
//!   distinct keys, and key order/whitespace matter. Values
//!   written through Relora always carry its canonical
//!   serialization, so they group consistently; externally
//!   written spellings may surface as unmatched-row errors.
//! - Text keys compare exactly (the default `BINARY`
//!   collation). A key column declared with a non-default
//!   collation (`COLLATE NOCASE`, `COLLATE RTRIM`, …) can make
//!   SQLite match rows exact grouping cannot represent; those
//!   surface as unmatched-row errors, never silent drops. Do
//!   not use non-`BINARY` collations on relation key columns.

use jiff::civil::Date;
use uuid::Uuid;

use crate::dialect::Dialect;
use crate::meta::ColumnType;
use crate::value::{ArrayElementType, Value};

/// How numeric keys convert before exact comparison,
/// determined by the pair of declared key types (see module
/// docs): Postgres compares a float against anything numeric
/// in `float8`, and integers against integers exactly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumericContext {
    /// Compare exact mathematical values.
    Exact,
    /// Either side is `FLOAT4`/`FLOAT8`: integers convert to
    /// `f64` (exact for `i16`/`i32`, lossy for `i64` beyond
    /// 2^53) and `f32` widens to `f64` exactly.
    ViaF64,
}

impl NumericContext {
    fn for_pair(parent_ty: ColumnType, target_ty: ColumnType) -> Self {
        if matches!(parent_ty, ColumnType::F32 | ColumnType::F64)
            || matches!(target_ty, ColumnType::F32 | ColumnType::F64)
        {
            Self::ViaF64
        } else {
            Self::Exact
        }
    }

    fn for_element_pair(parent: ArrayElementType, target: ArrayElementType) -> Self {
        if matches!(parent, ArrayElementType::F32 | ArrayElementType::F64)
            || matches!(target, ArrayElementType::F32 | ArrayElementType::F64)
        {
            Self::ViaF64
        } else {
            Self::Exact
        }
    }
}

/// An exact numeric key: NaN, an infinity, or a finite rational
/// `mantissa × 2^exponent` with an odd mantissa (zero is
/// mantissa 0, exponent 0, signless).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum NumericKey {
    /// NaN (equal to NaN, as in Postgres).
    Nan,
    /// Infinity; `true` for positive.
    Infinite(bool),
    /// Finite exact value.
    Finite {
        /// Odd mantissa (or zero).
        mantissa: i128,
        /// Binary exponent.
        exponent: i32,
    },
}

impl NumericKey {
    fn from_i128(value: i128) -> Self {
        Self::finite(value, 0)
    }

    fn from_u64(value: u64) -> Self {
        Self::finite(i128::from(value), 0)
    }

    fn from_f64(value: f64) -> Self {
        if value.is_nan() {
            return Self::Nan;
        }
        if value.is_infinite() {
            return Self::Infinite(value.is_sign_positive());
        }
        if value == 0.0 {
            return Self::finite(0, 0);
        }
        // Decompose IEEE 754 binary64: value = mantissa ×
        // 2^(unbiased_exponent - 52), with the implicit leading
        // bit for normals and none for subnormals.
        let bits = value.to_bits();
        let sign: i128 = if bits >> 63 == 1 { -1 } else { 1 };
        let exponent_field = i32::try_from((bits >> 52) & 0x7ff).unwrap_or(0);
        let fraction = i128::from(bits & ((1_u64 << 52) - 1));
        let (mantissa, exponent) = if exponent_field == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1_i128 << 52), exponent_field - 1075)
        };
        Self::finite(sign * mantissa, exponent)
    }

    /// Normalizes a finite rational to odd-mantissa form.
    fn finite(mantissa: i128, exponent: i32) -> Self {
        if mantissa == 0 {
            return Self::Finite {
                mantissa: 0,
                exponent: 0,
            };
        }
        let trailing = mantissa.unsigned_abs().trailing_zeros();
        let trailing_i32 = i32::try_from(trailing).unwrap_or(0);
        Self::Finite {
            mantissa: mantissa >> trailing,
            exponent: exponent + trailing_i32,
        }
    }
}

/// A canonicalized JSON value: object keys sorted, numbers
/// exact-numeric, recursively.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum JsonKey {
    /// JSON `null` (distinct from SQL NULL).
    Null,
    /// JSON boolean.
    Bool(bool),
    /// JSON number, compared numerically.
    Number(NumericKey),
    /// JSON string.
    Text(String),
    /// JSON array.
    Array(Vec<JsonKey>),
    /// JSON object, entries sorted by key.
    Object(Vec<(String, JsonKey)>),
}

impl JsonKey {
    fn canonical(value: &serde_json::Value) -> Self {
        match value {
            serde_json::Value::Null => Self::Null,
            serde_json::Value::Bool(v) => Self::Bool(*v),
            serde_json::Value::Number(number) => Self::Number(json_number_key(number)),
            serde_json::Value::String(text) => Self::Text(text.clone()),
            serde_json::Value::Array(items) => {
                Self::Array(items.iter().map(Self::canonical).collect())
            }
            serde_json::Value::Object(map) => {
                let mut entries: Vec<(String, JsonKey)> = map
                    .iter()
                    .map(|(key, value)| (key.clone(), Self::canonical(value)))
                    .collect();
                entries.sort_by(|left, right| left.0.cmp(&right.0));
                Self::Object(entries)
            }
        }
    }
}

/// Exact numeric form of a JSON number (`1` and `1.0` agree;
/// integers beyond `i64` keep their `u64` precision).
fn json_number_key(number: &serde_json::Number) -> NumericKey {
    if let Some(value) = number.as_i64() {
        NumericKey::from_i128(i128::from(value))
    } else if let Some(value) = number.as_u64() {
        NumericKey::from_u64(value)
    } else if let Some(value) = number.as_f64() {
        NumericKey::from_f64(value)
    } else {
        // Unreachable for serde_json numbers without arbitrary
        // precision; NaN keeps such a key from matching others.
        NumericKey::Nan
    }
}

/// A relation key in canonical, hashable form. SQL NULL is not
/// represented: null keys never query and never match.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum CanonicalKey {
    /// `BOOLEAN`.
    Bool(bool),
    /// Any integer/float width, compared numerically.
    Numeric(NumericKey),
    /// `TEXT` family.
    Text(String),
    /// `BYTEA`.
    Bytes(Vec<u8>),
    /// `UUID`.
    Uuid(Uuid),
    /// `TIMESTAMPTZ` since the Unix epoch, scaled by dialect:
    /// microseconds on Postgres (its storage precision),
    /// nanoseconds on SQLite (full precision). One executor
    /// speaks one dialect, so scales never mix.
    Timestamp(i128),
    /// `DATE`.
    Date(Date),
    /// `TIME` since midnight, scaled like [`Self::Timestamp`]
    /// (microseconds on Postgres, nanoseconds on SQLite).
    Time(i64),
    /// `JSONB`, canonicalized deeply.
    Json(JsonKey),
    /// Array key, elements canonicalized (`None` is a NULL
    /// element).
    Array(Vec<Option<CanonicalKey>>),
}

impl CanonicalKey {
    /// Canonicalizes a non-null key `value` from a relation
    /// whose parent key column is declared `parent_ty` and
    /// whose target key column is declared `target_ty`, under
    /// `dialect`'s comparison rules (see module docs). Both
    /// sides of the relation canonicalize with the same
    /// dialect and type pair, so the conversion the database
    /// applies to the pair is applied identically to parent
    /// and fetched keys.
    pub(crate) fn new(
        dialect: Dialect,
        value: &Value,
        parent_ty: ColumnType,
        target_ty: ColumnType,
    ) -> Self {
        // SQLite compares integers and reals exactly; only
        // Postgres rounds integers through float8 when a float
        // is involved in the pair.
        let numeric = match dialect {
            Dialect::Postgres => NumericContext::for_pair(parent_ty, target_ty),
            Dialect::Sqlite => NumericContext::Exact,
        };
        Self::with_context(dialect, value, numeric, parent_ty, target_ty)
    }

    fn with_context(
        dialect: Dialect,
        value: &Value,
        numeric: NumericContext,
        parent_ty: ColumnType,
        target_ty: ColumnType,
    ) -> Self {
        // SQLite cross-storage spellings: canonicalize by the
        // declared type pair, so a text spelling of the other
        // side's type groups with the typed value (and bool,
        // stored as integer 0/1, groups with integers).
        if dialect == Dialect::Sqlite
            && let Some(key) = sqlite_cross_storage_key(value, parent_ty, target_ty)
        {
            return key;
        }
        let sqlite = dialect == Dialect::Sqlite;
        match value {
            // Callers filter SQL NULL before canonicalizing; a
            // NULL reaching here (array elements are handled
            // separately) canonicalizes as JSON null, which no
            // parent key can equal unless it is itself JSON.
            Value::Null => Self::Json(JsonKey::Null),
            // On SQLite bool is integer storage (handled above
            // too, kept here so the match stays total by
            // value shape alone).
            Value::Bool(v) if sqlite => Self::Numeric(NumericKey::from_i128(i128::from(*v))),
            Value::Bool(v) => Self::Bool(*v),
            Value::I16(v) => Self::Numeric(numeric_key_i128(i128::from(*v), numeric)),
            Value::I32(v) => Self::Numeric(numeric_key_i128(i128::from(*v), numeric)),
            Value::I64(v) => Self::Numeric(numeric_key_i128(i128::from(*v), numeric)),
            Value::F32(v) => Self::Numeric(numeric_key_f32(*v, numeric)),
            Value::F64(v) => Self::Numeric(numeric_key_f64(*v, numeric)),
            Value::Text(v) => Self::Text(v.clone()),
            Value::Bytes(v) => Self::Bytes(v.clone()),
            Value::Uuid(v) => Self::Uuid(*v),
            Value::Timestamp(v) => Self::Timestamp(timestamp_key(*v, dialect)),
            Value::Date(v) => Self::Date(*v),
            Value::Time(v) => Self::Time(time_key(*v, dialect)),
            // SQLite JSON equality is text equality: the exact
            // serialization is the key, never the deep form.
            Value::Json(v) if sqlite => Self::Text(v.to_string()),
            Value::Json(v) => Self::Json(JsonKey::canonical(v)),
            Value::Array { items, .. } => {
                let element_context = match (parent_ty, target_ty) {
                    (ColumnType::Array(parent), ColumnType::Array(target)) => {
                        NumericContext::for_element_pair(parent, target)
                    }
                    _ => NumericContext::Exact,
                };
                Self::Array(
                    items
                        .iter()
                        .map(|item| match item {
                            Value::Null => None,
                            other => Some(Self::with_context(
                                dialect,
                                other,
                                element_context,
                                ColumnType::Unknown,
                                ColumnType::Unknown,
                            )),
                        })
                        .collect(),
                )
            }
        }
    }
}

/// Timestamp key scaled by dialect: Postgres stores/compares
/// microseconds (floor), SQLite text storage keeps the full
/// nanoseconds Relora binds.
fn timestamp_key(value: jiff::Timestamp, dialect: Dialect) -> i128 {
    match dialect {
        Dialect::Postgres => {
            i128::from(value.as_second()) * 1_000_000
                + i128::from(value.subsec_nanosecond().div_euclid(1_000))
        }
        Dialect::Sqlite => {
            i128::from(value.as_second()) * 1_000_000_000 + i128::from(value.subsec_nanosecond())
        }
    }
}

/// Time key scaled like [`timestamp_key`].
fn time_key(value: jiff::civil::Time, dialect: Dialect) -> i64 {
    let seconds =
        (i64::from(value.hour()) * 60 + i64::from(value.minute())) * 60 + i64::from(value.second());
    match dialect {
        Dialect::Postgres => seconds * 1_000_000 + i64::from(value.subsec_nanosecond() / 1_000),
        Dialect::Sqlite => seconds * 1_000_000_000 + i64::from(value.subsec_nanosecond()),
    }
}

/// SQLite-only canonicalization for values whose storage
/// spelling differs from the other side's declared type.
/// Returns `None` when the value already canonicalizes by its
/// own shape (the common same-type case).
fn sqlite_cross_storage_key(
    value: &Value,
    parent_ty: ColumnType,
    target_ty: ColumnType,
) -> Option<CanonicalKey> {
    let pair_has = |wanted: ColumnType| parent_ty == wanted || target_ty == wanted;
    match value {
        // Bool is integer 0/1 storage on SQLite.
        Value::Bool(v) => Some(CanonicalKey::Numeric(NumericKey::from_i128(i128::from(*v)))),
        Value::Text(text) => {
            if pair_has(ColumnType::Uuid)
                && let Ok(uuid) = text.parse::<Uuid>()
            {
                return Some(CanonicalKey::Uuid(uuid));
            }
            if pair_has(ColumnType::Timestamp)
                && let Some(timestamp) = crate::dialect::parse_timestamp_text(text)
            {
                return Some(CanonicalKey::Timestamp(timestamp_key(
                    timestamp,
                    Dialect::Sqlite,
                )));
            }
            if pair_has(ColumnType::Date)
                && let Ok(date) = text.parse::<Date>()
            {
                return Some(CanonicalKey::Date(date));
            }
            if pair_has(ColumnType::Time)
                && let Ok(time) = text.parse::<jiff::civil::Time>()
            {
                return Some(CanonicalKey::Time(time_key(time, Dialect::Sqlite)));
            }
            // A text spelling of a number against a numeric or
            // bool column: column affinity converts it to the
            // number for comparison/storage, so group by the
            // number. (`001` and `1` are the same key there.)
            let numeric_pair = [parent_ty, target_ty].iter().any(|ty| {
                matches!(
                    ty,
                    ColumnType::Bool
                        | ColumnType::I16
                        | ColumnType::I32
                        | ColumnType::I64
                        | ColumnType::F32
                        | ColumnType::F64
                )
            });
            if numeric_pair {
                if let Ok(int) = text.parse::<i64>() {
                    return Some(CanonicalKey::Numeric(NumericKey::from_i128(i128::from(
                        int,
                    ))));
                }
                if let Ok(float) = text.parse::<f64>()
                    && float.is_finite()
                {
                    return Some(CanonicalKey::Numeric(NumericKey::from_f64(float)));
                }
            }
            None
        }
        _ => None,
    }
}

/// Integer key under the pair's numeric context: when either
/// side is a float, Postgres converts the integer to `float8`
/// for the comparison — never to `float4`, so `i16`/`i32`
/// keys keep their exact value against a `FLOAT4` column and
/// only `i64` beyond 2^53 rounds.
#[allow(clippy::cast_precision_loss)]
fn numeric_key_i128(value: i128, context: NumericContext) -> NumericKey {
    match context {
        NumericContext::Exact => NumericKey::from_i128(value),
        // i128 here only ever holds an i16/i32/i64 key value.
        NumericContext::ViaF64 => NumericKey::from_f64(value as f64),
    }
}

/// `f32` key: widening to `f64` is exact in every context,
/// matching Postgres's `float4`-to-`float8` widening.
fn numeric_key_f32(value: f32, _context: NumericContext) -> NumericKey {
    NumericKey::from_f64(f64::from(value))
}

/// `f64` key: already the comparison type whenever a float is
/// involved, and exact otherwise.
fn numeric_key_f64(value: f64, _context: NumericContext) -> NumericKey {
    NumericKey::from_f64(value)
}

#[cfg(test)]
mod tests;

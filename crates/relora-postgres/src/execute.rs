//! Shared execution helpers over a single Postgres connection.
//!
//! `Database` (pool) and `Transaction` both funnel into these
//! functions so binding, decoding, error mapping, and tracing are
//! identical inside and outside transactions. Tracing records only
//! the operation, table name, parameter count, and row count —
//! never SQL text or values.

use relora_core::{ArrayElementType, Error, Model, RawRow, Result, Value};
use sqlx::postgres::{PgArgumentBuffer, PgArguments, PgConnection, PgTypeInfo};
use sqlx::query::Query;
use sqlx::{Encode, Postgres, Type};
use uuid::Uuid;

use crate::decode::decode_row;
use crate::error_map::map_error;
use crate::temporal::{PgDate, PgTime, PgTimestamp, date_encode_error, timestamp_encode_error};

/// A SQL NULL parameter with unspecified type (OID 0), so Postgres
/// infers the type from context (the target column) instead of
/// sqlx guessing one. This is what makes `Value::Null` bindable
/// into columns of any type.
struct PgNull;

impl Type<Postgres> for PgNull {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(sqlx::postgres::types::Oid(0))
    }

    fn compatible(_ty: &PgTypeInfo) -> bool {
        true
    }
}

impl Encode<'_, Postgres> for PgNull {
    fn encode_by_ref(
        &self,
        _buf: &mut PgArgumentBuffer,
    ) -> std::result::Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        Ok(sqlx::encode::IsNull::Yes)
    }
}

type PgQuery<'q> = Query<'q, Postgres, PgArguments>;

/// Binds all parameters onto a query, in order.
///
/// # Errors
///
/// Returns [`Error::Encode`] for an array whose elements do not
/// match its declared element type (or are nested): mismatched
/// elements are never silently bound as NULL.
fn bind_params(mut query: PgQuery<'_>, params: Vec<Value>) -> Result<PgQuery<'_>> {
    for param in params {
        query = bind_value(query, param)?;
    }
    Ok(query)
}

/// Pre-validates temporal encode range (scalar and array
/// elements): a jiff timestamp/date earlier than Postgres can
/// store (4713 BC) is a clear [`Error::Encode`] before the
/// statement is built, never a server-side range failure.
///
/// # Errors
///
/// Returns [`Error::Encode`] naming the type and Postgres
/// range, never the value.
fn validate_temporal_range(value: &Value) -> Result<()> {
    let message = match value {
        Value::Timestamp(v) => timestamp_encode_error(*v),
        Value::Date(v) => date_encode_error(*v),
        Value::Array { items, .. } => {
            for item in items {
                validate_temporal_range(item)?;
            }
            None
        }
        _ => None,
    };
    match message {
        Some(message) => Err(Error::Encode {
            message: message.to_owned(),
        }),
        None => Ok(()),
    }
}

/// Binds one value. Arrays bind as `Vec<Option<T>>` chosen by
/// their declared element type, so empty and all-NULL arrays keep
/// the correct Postgres array type (`BIGINT[]`, `UUID[]`, ...).
fn bind_value(query: PgQuery<'_>, value: Value) -> Result<PgQuery<'_>> {
    value.validate_array()?;
    validate_temporal_range(&value)?;
    let query = match value {
        Value::Bool(v) => query.bind(v),
        Value::I16(v) => query.bind(v),
        Value::I32(v) => query.bind(v),
        Value::I64(v) => query.bind(v),
        Value::F32(v) => query.bind(v),
        Value::F64(v) => query.bind(v),
        Value::Text(v) => query.bind(v),
        Value::Bytes(v) => query.bind(v),
        Value::Uuid(v) => query.bind(v),
        Value::Timestamp(v) => query.bind(PgTimestamp(v)),
        Value::Date(v) => query.bind(PgDate(v)),
        Value::Time(v) => query.bind(PgTime(v)),
        Value::Json(v) => query.bind(v),
        Value::Array { element, items } => bind_array(query, element, items)?,
        // NULL binds with unspecified type.
        Value::Null => query.bind(PgNull),
        // A future Value variant (non_exhaustive) must never
        // silently bind as NULL: that would write NULL where the
        // caller supplied a value.
        _ => {
            return Err(Error::Encode {
                message: "unsupported Value variant for Postgres binding".to_owned(),
            });
        }
    };
    Ok(query)
}

/// Binds an array value as `Vec<Option<T>>` for its declared
/// element type. Elements were validated by
/// [`Value::validate_array`], so every non-NULL element matches;
/// NULL elements stay NULL and length is preserved.
fn bind_array(
    query: PgQuery<'_>,
    element: ArrayElementType,
    items: Vec<Value>,
) -> Result<PgQuery<'_>> {
    macro_rules! bind_typed {
        ($ty:ty, $variant:ident) => {{
            let typed: Vec<Option<$ty>> = items
                .into_iter()
                .map(|item| match item {
                    Value::$variant(v) => Some(v.into()),
                    _ => None,
                })
                .collect();
            query.bind(typed)
        }};
    }
    let query = match element {
        ArrayElementType::Bool => bind_typed!(bool, Bool),
        ArrayElementType::I16 => bind_typed!(i16, I16),
        ArrayElementType::I32 => bind_typed!(i32, I32),
        ArrayElementType::I64 => bind_typed!(i64, I64),
        ArrayElementType::F32 => bind_typed!(f32, F32),
        ArrayElementType::F64 => bind_typed!(f64, F64),
        ArrayElementType::Text => bind_typed!(String, Text),
        ArrayElementType::Bytes => bind_typed!(Vec<u8>, Bytes),
        ArrayElementType::Uuid => bind_typed!(Uuid, Uuid),
        ArrayElementType::Timestamp => bind_typed!(PgTimestamp, Timestamp),
        ArrayElementType::Date => bind_typed!(PgDate, Date),
        ArrayElementType::Time => bind_typed!(PgTime, Time),
        ArrayElementType::Json => bind_typed!(serde_json::Value, Json),
        // A future element type (non_exhaustive) must never
        // silently bind as NULL.
        _ => {
            return Err(Error::Encode {
                message: "unsupported array element type for Postgres binding".to_owned(),
            });
        }
    };
    Ok(query)
}

/// Builds a bound query. The SQL comes from Relora's generator or
/// from an `AssertSqlSafe` raw call site; either way it is asserted
/// safe here, at the single funnel point.
pub(crate) fn bound_query(sql: &str, params: Vec<Value>) -> Result<PgQuery<'_>> {
    let sql = cache_keyed_sql(sql, &params);
    bind_params(sqlx::query(sqlx::AssertSqlSafe(sql)), params)
}

/// Appends a parameter-type signature comment to `sql`.
///
/// sqlx caches prepared statements per connection keyed by SQL
/// text alone, ignoring the bound parameter types: the same
/// SQL first prepared with an `i64` parameter and then executed
/// with an `i32` parameter reuses the `int8` statement and
/// fails server-side (SQLSTATE `08P01`, or a misread binary
/// parameter), poisoning any enclosing transaction. The same
/// collision arises from generated SQL alone — for example an
/// `IN` list over an `f32` column bound first with `i32` keys
/// and then with `i64` keys. Keying the statement cache by
/// SQL *and* parameter types (via a trailing comment, which
/// Postgres ignores) keeps prepared-statement caching while
/// making each type signature prepare its own statement. The
/// signature names types only, never values, and is visible
/// in server-side statement text (`pg_stat_activity`).
fn cache_keyed_sql(sql: &str, params: &[Value]) -> String {
    let mut keyed = String::with_capacity(sql.len() + 24 + params.len() * 8);
    keyed.push_str(sql);
    keyed.push_str("\n/*relora:params=");
    for (index, param) in params.iter().enumerate() {
        if index > 0 {
            keyed.push(',');
        }
        keyed.push_str(param_type_name(param));
    }
    keyed.push_str("*/");
    keyed
}

/// The Postgres type a value binds as, for
/// [`cache_keyed_sql`]'s signature. Must stay in lockstep with
/// [`bind_value`]: every distinct bound type needs a distinct
/// name, and `Value::Null` binds with unspecified type.
fn param_type_name(value: &Value) -> &'static str {
    match value {
        Value::Bool(_) => "bool",
        Value::I16(_) => "int2",
        Value::I32(_) => "int4",
        Value::I64(_) => "int8",
        Value::F32(_) => "float4",
        Value::F64(_) => "float8",
        Value::Text(_) => "text",
        Value::Bytes(_) => "bytea",
        Value::Uuid(_) => "uuid",
        Value::Timestamp(_) => "timestamptz",
        Value::Date(_) => "date",
        Value::Time(_) => "time",
        Value::Json(_) => "jsonb",
        Value::Null => "null",
        Value::Array { element, .. } => match element {
            ArrayElementType::Bool => "bool[]",
            ArrayElementType::I16 => "int2[]",
            ArrayElementType::I32 => "int4[]",
            ArrayElementType::I64 => "int8[]",
            ArrayElementType::F32 => "float4[]",
            ArrayElementType::F64 => "float8[]",
            ArrayElementType::Text => "text[]",
            ArrayElementType::Bytes => "bytea[]",
            ArrayElementType::Uuid => "uuid[]",
            ArrayElementType::Timestamp => "timestamptz[]",
            ArrayElementType::Date => "date[]",
            ArrayElementType::Time => "time[]",
            ArrayElementType::Json => "jsonb[]",
            // A future element type errors in `bind_array`
            // before execution; its signature never reaches
            // the server.
            _ => "unknown[]",
        },
        // A future variant errors in `bind_value` before
        // execution; its signature never reaches the server.
        _ => "unknown",
    }
}

/// Fetches raw rows on one connection.
pub(crate) async fn fetch_rows_on(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Value>,
) -> Result<Vec<RawRow>> {
    let param_count = params.len();
    let rows = bound_query(sql, params)?
        .fetch_all(conn)
        .await
        .map_err(|err| map_error("fetch rows", err))?;
    tracing::debug!(params = param_count, rows = rows.len(), "fetched rows");
    rows.iter().map(decode_row).collect()
}

/// Fetches and decodes models on one connection.
pub(crate) async fn fetch_models_on<M: Model>(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Value>,
) -> Result<Vec<M>> {
    let rows = fetch_rows_on(conn, sql, params).await?;
    tracing::debug!(table = M::TABLE.name, rows = rows.len(), "fetched models");
    rows.into_iter()
        .map(|row| M::from_values(row.into_values()))
        .collect()
}

/// Executes a statement on one connection, returning rows affected.
pub(crate) async fn execute_on(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Value>,
) -> Result<u64> {
    let param_count = params.len();
    let result = bound_query(sql, params)?
        .execute(conn)
        .await
        .map_err(|err| map_error("execute query", err))?;
    let affected = result.rows_affected();
    tracing::debug!(
        params = param_count,
        rows_affected = affected,
        "executed query"
    );
    Ok(affected)
}

/// Fetches a single `i64` scalar (first column of first row).
pub(crate) async fn fetch_scalar_i64_on(
    conn: &mut PgConnection,
    sql: &str,
    params: Vec<Value>,
) -> Result<Option<i64>> {
    let rows = fetch_rows_on(conn, sql, params).await?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let Some((column, value)) = row.columns().first() else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::I64(v) => Ok(Some(*v)),
        Value::I32(v) => Ok(Some(i64::from(*v))),
        Value::I16(v) => Ok(Some(i64::from(*v))),
        other => Err(Error::decode(
            column.clone(),
            format!("expected integer scalar, found {}", other.type_name()),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_distinguishes_parameter_types() {
        // Same SQL, different parameter types: distinct cache
        // keys, so sqlx never reuses a statement prepared for
        // another type signature.
        let i64_sql = cache_keyed_sql("SELECT $1", &[Value::I64(1)]);
        let i32_sql = cache_keyed_sql("SELECT $1", &[Value::I32(1)]);
        assert_ne!(i64_sql, i32_sql);
        assert_eq!(i64_sql, "SELECT $1\n/*relora:params=int8*/");
        assert_eq!(
            cache_keyed_sql(
                "SELECT $1, $2, $3",
                &[
                    Value::Text("x".to_owned()),
                    Value::Null,
                    Value::array(ArrayElementType::F32, vec![]).unwrap(),
                ],
            ),
            "SELECT $1, $2, $3\n/*relora:params=text,null,float4[]*/"
        );
        assert_eq!(
            cache_keyed_sql("SELECT 1", &[]),
            "SELECT 1\n/*relora:params=*/"
        );
        // Values never appear in the signature.
        assert!(!cache_keyed_sql("SELECT $1", &[Value::I64(41)]).contains("41"));
    }

    #[test]
    fn mismatched_array_elements_are_encode_errors() {
        let bad = Value::Array {
            element: ArrayElementType::I64,
            items: vec![Value::I64(1), Value::Text("x".to_owned())],
        };
        let err = bound_query("SELECT $1", vec![bad]).err().unwrap();
        assert!(matches!(err, Error::Encode { .. }), "{err:?}");
        let nested = Value::Array {
            element: ArrayElementType::I64,
            items: vec![Value::array(ArrayElementType::I64, vec![]).unwrap()],
        };
        assert!(matches!(
            bound_query("SELECT $1", vec![nested]),
            Err(Error::Encode { .. })
        ));
        // Empty and all-NULL typed arrays bind fine.
        assert!(
            bound_query(
                "SELECT $1",
                vec![Value::array(ArrayElementType::Uuid, vec![]).unwrap()]
            )
            .is_ok()
        );
        assert!(
            bound_query(
                "SELECT $1",
                vec![Value::array(ArrayElementType::I64, vec![Value::Null, Value::Null]).unwrap()]
            )
            .is_ok()
        );
    }

    #[test]
    fn out_of_range_temporal_values_are_encode_errors() {
        use relora_core::jiff::Timestamp;
        use relora_core::jiff::civil::Date;

        // jiff's minima predate Postgres's 4713 BC bound.
        for value in [
            Value::Timestamp(Timestamp::MIN),
            Value::Date(Date::new(-9999, 1, 1).unwrap()),
            Value::array(
                ArrayElementType::Timestamp,
                vec![Value::Timestamp(Timestamp::MIN)],
            )
            .unwrap(),
            Value::array(
                ArrayElementType::Date,
                vec![Value::Date(Date::new(-9999, 1, 1).unwrap())],
            )
            .unwrap(),
        ] {
            let err = bound_query("SELECT $1", vec![value]).err().unwrap();
            assert!(matches!(err, Error::Encode { .. }), "{err:?}");
            assert!(err.to_string().contains("out of range"), "{err}");
            assert!(err.to_string().contains("4713 BC"), "{err}");
        }
        // The Postgres lower bound itself binds fine.
        assert!(
            bound_query(
                "SELECT $1",
                vec![Value::Date(Date::new(-4712, 1, 1).unwrap())]
            )
            .is_ok()
        );
        assert!(
            bound_query(
                "SELECT $1",
                vec![Value::Timestamp(
                    "-004712-01-01T00:00:00Z".parse::<Timestamp>().unwrap()
                )]
            )
            .is_ok()
        );
    }
}

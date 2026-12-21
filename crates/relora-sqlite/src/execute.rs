//! Shared execution helpers over a single SQLite connection.
//!
//! `Database` (pool) and `Transaction` both funnel into these
//! functions so binding, decoding, error mapping, and tracing
//! are identical inside and outside transactions. Tracing
//! records only the operation, table name, parameter count, and
//! row count — never SQL text or values.
//!
//! Binding converts each [`Value`] to its SQLite storage class
//! (see the crate docs for the mapping table); arrays are an
//! [`Error::Encode`], never silently serialized. Model decoding
//! is guided by the model's column metadata through
//! [`Dialect::coerce_decoded`], because storage classes alone
//! cannot distinguish bool/timestamp/uuid/json from plain
//! integer/text. Raw rows decode by storage class only.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use relora_core::{Dialect, Error, Model, RawRow, Result, Value};
use sqlx::query::Query;
use sqlx::sqlite::{SqliteArguments, SqliteConnection, SqliteRow};
use sqlx::{Column as _, Row as _, Sqlite, TypeInfo as _, ValueRef as _};

use crate::error_map::map_error;

type SqliteQuery<'q> = Query<'q, Sqlite, SqliteArguments>;

/// Builds a bound query. The SQL comes from Relora's generator
/// or from an `AssertSqlSafe` raw call site; either way it is
/// asserted safe here, at the single funnel point.
///
/// # Errors
///
/// Returns [`Error::Encode`] for array values (unsupported on
/// SQLite) and out-of-range temporal values.
pub(crate) fn bound_query(sql: &str, params: Vec<Value>) -> Result<SqliteQuery<'_>> {
    let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
    for param in params {
        query = bind_value(query, param)?;
    }
    Ok(query)
}

/// Binds one value in its SQLite storage class.
fn bind_value(query: SqliteQuery<'_>, value: Value) -> Result<SqliteQuery<'_>> {
    let query = match value {
        Value::Bool(v) => query.bind(i64::from(v)),
        Value::I16(v) => query.bind(i64::from(v)),
        Value::I32(v) => query.bind(i64::from(v)),
        Value::I64(v) => query.bind(v),
        // SQLite has no NaN: binding one stores NULL, silently
        // writing a different value than the caller supplied
        // (or failing NOT NULL far from the cause). Reject it
        // as an encode error, like arrays. Infinities are
        // representable REAL values and bind normally.
        Value::F32(v) if v.is_nan() => {
            return Err(Error::Encode {
                message: "NaN cannot be stored on sqlite (it would become NULL)".to_owned(),
            });
        }
        Value::F64(v) if v.is_nan() => {
            return Err(Error::Encode {
                message: "NaN cannot be stored on sqlite (it would become NULL)".to_owned(),
            });
        }
        Value::F32(v) => query.bind(f64::from(v)),
        Value::F64(v) => query.bind(v),
        Value::Text(v) => query.bind(v),
        Value::Bytes(v) => query.bind(v),
        Value::Uuid(v) => query.bind(v.to_string()),
        Value::Timestamp(v) => query.bind(timestamp_text(v)?),
        Value::Date(v) => query.bind(date_text(v)?),
        Value::Time(v) => query.bind(format!("{v:.9}")),
        Value::Json(v) => query.bind(v.to_string()),
        Value::Array { .. } => {
            return Err(Error::Encode {
                message: "array values are not supported on sqlite".to_owned(),
            });
        }
        Value::Null => query.bind(Option::<i64>::None),
        // A future Value variant (non_exhaustive) must never
        // silently bind as NULL: that would write NULL where
        // the caller supplied a value.
        _ => {
            return Err(Error::Encode {
                message: "unsupported Value variant for sqlite binding".to_owned(),
            });
        }
    };
    Ok(query)
}

/// Fixed-width RFC 3339 UTC text for a timestamp, so
/// lexicographic order is chronological order.
///
/// # Errors
///
/// Returns [`Error::Encode`] for years outside `0000..=9999`,
/// whose text form would not sort chronologically.
fn timestamp_text(value: jiff::Timestamp) -> Result<String> {
    let year = value
        .strftime("%Y")
        .to_string()
        .parse::<i32>()
        .map_err(|_| Error::Encode {
            message: "timestamp year out of range for sqlite text storage".to_owned(),
        })?;
    if !(0..=9999).contains(&year) {
        return Err(Error::Encode {
            message: "timestamp year outside 0000..=9999 is not supported on sqlite \
                      (fixed-width text storage)"
                .to_owned(),
        });
    }
    Ok(format!("{value:.9}"))
}

/// ISO date text, with the same year-range rule as timestamps.
///
/// # Errors
///
/// Returns [`Error::Encode`] for years outside `0000..=9999`.
fn date_text(value: jiff::civil::Date) -> Result<String> {
    if !(0..=9999).contains(&value.year()) {
        return Err(Error::Encode {
            message: "date year outside 0000..=9999 is not supported on sqlite \
                      (fixed-width text storage)"
                .to_owned(),
        });
    }
    Ok(value.to_string())
}

/// Decodes one raw row by storage class: `INTEGER` → `I64`,
/// `REAL` → `F64`, `TEXT` → `Text`, `BLOB` → `Bytes`, `NULL` →
/// `Null`. Model decoding coerces from there via metadata.
pub(crate) fn decode_row(row: &SqliteRow) -> Result<RawRow> {
    let mut columns = Vec::with_capacity(row.len());
    for (index, column) in row.columns().iter().enumerate() {
        let name = column.name().to_owned();
        let raw = row
            .try_get_raw(index)
            .map_err(|err| map_error("decode row", err))?;
        let value = if raw.is_null() {
            Value::Null
        } else {
            match raw.type_info().name() {
                "INTEGER" | "BOOLEAN" => Value::I64(
                    row.try_get::<i64, _>(index)
                        .map_err(|err| map_error("decode row", err))?,
                ),
                "REAL" => Value::F64(
                    row.try_get::<f64, _>(index)
                        .map_err(|err| map_error("decode row", err))?,
                ),
                "TEXT" | "DATE" | "TIME" | "DATETIME" => Value::Text(
                    row.try_get::<String, _>(index)
                        .map_err(|err| map_error("decode row", err))?,
                ),
                "BLOB" => Value::Bytes(
                    row.try_get::<Vec<u8>, _>(index)
                        .map_err(|err| map_error("decode row", err))?,
                ),
                other => {
                    return Err(Error::decode(
                        name,
                        format!("unsupported sqlite storage class {other}"),
                    ));
                }
            }
        };
        columns.push((name, value));
    }
    Ok(RawRow::new(columns))
}

/// Decodes one row into model `M`, coercing each value through
/// the model's column metadata (bool/timestamp/uuid/json text
/// and integer storage map back to their Relora types).
pub(crate) fn decode_model<M: Model>(row: &SqliteRow) -> Result<M> {
    let raw = decode_row(row)?.into_values();
    relora_core::model::check_value_count(&M::TABLE, &raw)?;
    let values = raw
        .into_iter()
        .zip(M::TABLE.columns.iter())
        .map(|(value, column)| Dialect::Sqlite.coerce_decoded(column, value))
        .collect::<Result<Vec<_>>>()?;
    M::from_values(values)
}

/// Runs one statement attempt, retrying SQLite lock
/// contention until `busy_timeout` has elapsed, then
/// surfaces [`Error::LockTimeout`].
///
/// This is the bounded wait `busy_timeout` alone cannot
/// provide on a shared-cache in-memory database: table
/// locks there return `SQLITE_LOCKED_SHAREDCACHE`
/// immediately, without invoking SQLite's busy handler,
/// so a contended statement would fail instantly (or,
/// through the pool reset, churn connections until the
/// acquire timeout) instead of waiting the configured
/// timeout. On a file database the busy handler already
/// waits inside the first attempt; it returns after
/// `busy_timeout`, the deadline has passed, and no retry
/// happens — the total wait stays the configured one.
/// A zero `busy_timeout` is one attempt, fail-fast.
///
/// Retrying is safe for a single statement: SQLite
/// statement atomicity rolls back a statement that fails
/// with `SQLITE_LOCKED`/`SQLITE_BUSY`, so no partial
/// write can double-apply, and a fetch simply re-reads.
/// Only the lock wait is bounded here — a statement that
/// is merely slow (not lock-blocked) is never
/// interrupted, matching `busy_timeout` semantics.
pub(crate) async fn retry_locked<T, F>(
    conn: &mut SqliteConnection,
    busy_timeout: Duration,
    mut attempt: F,
) -> Result<T>
where
    F: for<'a> FnMut(
        &'a mut SqliteConnection,
    ) -> Pin<Box<dyn Future<Output = Result<T>> + Send + 'a>>,
{
    let deadline = tokio::time::Instant::now() + busy_timeout;
    let mut backoff = Duration::from_millis(2);
    loop {
        match attempt(&mut *conn).await {
            Err(Error::LockTimeout) => {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(Error::LockTimeout);
                }
                tokio::time::sleep(backoff.min(deadline - now)).await;
                backoff = (backoff * 2).min(Duration::from_millis(25));
            }
            result => return result,
        }
    }
}

/// Fetches raw rows on one connection.
pub(crate) async fn fetch_rows_on(
    conn: &mut SqliteConnection,
    busy_timeout: Duration,
    sql: &str,
    params: Vec<Value>,
) -> Result<Vec<RawRow>> {
    let param_count = params.len();
    let rows = retry_locked(conn, busy_timeout, |conn| {
        let params = params.clone();
        let sql = sql.to_owned();
        Box::pin(async move {
            bound_query(&sql, params)?
                .fetch_all(conn)
                .await
                .map_err(|err| map_error("fetch rows", err))
        })
    })
    .await?;
    tracing::debug!(params = param_count, rows = rows.len(), "fetched rows");
    rows.iter().map(decode_row).collect()
}

/// Fetches and decodes models on one connection.
pub(crate) async fn fetch_models_on<M: Model>(
    conn: &mut SqliteConnection,
    busy_timeout: Duration,
    sql: &str,
    params: Vec<Value>,
) -> Result<Vec<M>> {
    let param_count = params.len();
    let rows = retry_locked(conn, busy_timeout, |conn| {
        let params = params.clone();
        let sql = sql.to_owned();
        Box::pin(async move {
            bound_query(&sql, params)?
                .fetch_all(conn)
                .await
                .map_err(|err| map_error("fetch models", err))
        })
    })
    .await?;
    tracing::debug!(
        table = M::TABLE.name,
        params = param_count,
        rows = rows.len(),
        "fetched models"
    );
    rows.iter().map(decode_model::<M>).collect()
}

/// Executes a statement on one connection, returning rows
/// affected.
pub(crate) async fn execute_on(
    conn: &mut SqliteConnection,
    busy_timeout: Duration,
    sql: &str,
    params: Vec<Value>,
) -> Result<u64> {
    let param_count = params.len();
    let result = retry_locked(conn, busy_timeout, |conn| {
        let params = params.clone();
        let sql = sql.to_owned();
        Box::pin(async move {
            bound_query(&sql, params)?
                .execute(conn)
                .await
                .map_err(|err| map_error("execute query", err))
        })
    })
    .await?;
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
    conn: &mut SqliteConnection,
    busy_timeout: Duration,
    sql: &str,
    params: Vec<Value>,
) -> Result<Option<i64>> {
    let rows = fetch_rows_on(conn, busy_timeout, sql, params).await?;
    let Some(row) = rows.into_iter().next() else {
        return Ok(None);
    };
    let Some((column, value)) = row.columns().first() else {
        return Ok(None);
    };
    match value {
        Value::Null => Ok(None),
        Value::I64(v) => Ok(Some(*v)),
        other => Err(Error::decode(
            column.clone(),
            format!("expected integer scalar, found {}", other.type_name()),
        )),
    }
}

/// Runs `statements` atomically on one connection under a
/// savepoint: releases it when every statement succeeds,
/// rolls back to it (and releases it) on the first failure,
/// so no statement of the batch persists — including when
/// `validate` rejects the collected rows. Outside a
/// transaction the savepoint starts one and releasing it
/// commits; inside a transaction it nests, leaving the outer
/// transaction usable after a batch failure. This backs
/// `Executor::fetch_rows_atomic` for both `Database` (pinned
/// pooled connection) and `Transaction`.
pub(crate) async fn fetch_rows_atomic_on<V>(
    conn: &mut SqliteConnection,
    busy_timeout: Duration,
    statements: Vec<(relora_core::OwnedSql, Vec<Value>)>,
    validate: V,
) -> Result<Vec<Vec<RawRow>>>
where
    V: FnOnce(&[Vec<RawRow>]) -> Result<()>,
{
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let name = format!("relora_atomic_{}", COUNTER.fetch_add(1, Ordering::Relaxed));
    // The name is counter-derived, never caller input.
    let control = |sql: String| sqlx::raw_sql(sqlx::AssertSqlSafe(sql));
    retry_locked(conn, busy_timeout, |conn| {
        let sql = format!("SAVEPOINT {name}");
        Box::pin(async move {
            sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                .execute(conn)
                .await
                .map_err(|err| map_error("begin atomic batch", err))
        })
    })
    .await?;
    let mut batches = Vec::with_capacity(statements.len());
    let mut failure = None;
    for (sql, params) in statements {
        match fetch_rows_on(conn, busy_timeout, sql.as_str(), params).await {
            Ok(rows) => batches.push(rows),
            Err(err) => {
                failure = Some(err);
                break;
            }
        }
    }
    // Validation runs inside the savepoint: its error
    // rolls the batch back like a statement error.
    let failure = failure.or_else(|| validate(&batches).err());
    match failure {
        None => {
            retry_locked(conn, busy_timeout, |conn| {
                let sql = format!("RELEASE {name}");
                Box::pin(async move {
                    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                        .execute(conn)
                        .await
                        .map_err(|err| map_error("commit atomic batch", err))
                })
            })
            .await?;
            Ok(batches)
        }
        Some(err) => {
            if let Err(rollback_err) = control(format!("ROLLBACK TO {name}"))
                .execute(&mut *conn)
                .await
            {
                tracing::warn!(
                    error = %map_error("roll back atomic batch", rollback_err),
                    "atomic batch rollback failed; propagating original error"
                );
            } else if let Err(release_err) =
                control(format!("RELEASE {name}")).execute(&mut *conn).await
            {
                tracing::warn!(
                    error = %map_error("release atomic batch savepoint", release_err),
                    "atomic batch savepoint release failed; propagating original error"
                );
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_text_is_fixed_width_and_sorts() {
        let whole: jiff::Timestamp = "2026-12-21T01:02:03Z".parse().unwrap();
        let frac: jiff::Timestamp = "2026-12-21T01:02:03.5Z".parse().unwrap();
        assert_eq!(
            timestamp_text(whole).unwrap(),
            "2026-12-21T01:02:03.000000000Z"
        );
        assert!(timestamp_text(whole).unwrap() < timestamp_text(frac).unwrap());
        assert!(timestamp_text(jiff::Timestamp::MIN).is_err());
        assert!(timestamp_text(jiff::Timestamp::MAX).is_ok());
    }

    #[test]
    fn nan_binding_is_encode_error() {
        for value in [Value::F32(f32::NAN), Value::F64(f64::NAN)] {
            let err = bound_query("SELECT ?", vec![value]).err().unwrap();
            assert!(matches!(err, Error::Encode { .. }), "{err:?}");
        }
        // Infinities are representable and bind fine.
        assert!(bound_query("SELECT ?", vec![Value::F64(f64::INFINITY)]).is_ok());
    }

    #[test]
    fn array_binding_is_encode_error() {
        let value = Value::array(relora_core::ArrayElementType::I64, vec![Value::I64(1)]).unwrap();
        let err = bound_query("SELECT ?", vec![value]).err().unwrap();
        assert!(matches!(err, Error::Encode { .. }), "{err:?}");
    }
}

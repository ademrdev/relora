//! The prepared-statement cache-key signature appended to
//! every Postgres statement (see `cache_keyed_sql`).

use relora_core::{ArrayElementType, Value};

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
///
/// Consecutive parameters of one type run-length encode as
/// `int8*100` (a 100-key `IN` list is the common case, and
/// spelling every type out made the cache key — copied and
/// hashed per query — hundreds of bytes). The encoding is
/// unambiguous: type names contain no `*` or `,`, a run of
/// one spells just the name, and the count is the run
/// length, so distinct type sequences always produce
/// distinct signatures.
pub(super) fn cache_keyed_sql(sql: &str, params: &[Value]) -> String {
    // Size the signature in a first pass so the keyed SQL is
    // built in one allocation: name per run, plus `*count`
    // for runs longer than one, plus separators.
    let mut signature_len = 0_usize;
    let mut runs = 0_usize;
    for (name, run) in param_runs(params) {
        signature_len += name.len() + if run > 1 { 1 + digits(run) } else { 0 };
        runs += 1;
    }
    if runs > 1 {
        signature_len += runs - 1;
    }
    let mut keyed = String::with_capacity(sql.len() + 20 + signature_len);
    keyed.push_str(sql);
    keyed.push_str("\n/*relora:params=");
    for (index, (name, run)) in param_runs(params).enumerate() {
        if index > 0 {
            keyed.push(',');
        }
        keyed.push_str(name);
        if run > 1 {
            keyed.push('*');
            push_usize(&mut keyed, run);
        }
    }
    keyed.push_str("*/");
    keyed
}

/// Consecutive same-type parameter runs as `(type name, run
/// length)`, for [`cache_keyed_sql`]'s signature.
fn param_runs(params: &[Value]) -> impl Iterator<Item = (&'static str, usize)> + '_ {
    let mut index = 0;
    std::iter::from_fn(move || {
        if index >= params.len() {
            return None;
        }
        let name = param_type_name(&params[index]);
        let mut run = 1;
        while index + run < params.len() && param_type_name(&params[index + run]) == name {
            run += 1;
        }
        index += run;
        Some((name, run))
    })
}

/// Decimal digit count of `value` (at least one).
fn digits(mut value: usize) -> usize {
    let mut count = 1;
    while value >= 10 {
        value /= 10;
        count += 1;
    }
    count
}

/// Appends `value` in decimal without `fmt` machinery; the
/// run-length counts in [`cache_keyed_sql`] are the only
/// numbers rendered per query.
fn push_usize(out: &mut String, value: usize) {
    let mut buffer = [0_u8; 20];
    let mut pos = buffer.len();
    let mut rest = value;
    loop {
        pos -= 1;
        buffer[pos] = b'0' + u8::try_from(rest % 10).unwrap_or(0);
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if let Ok(text) = std::str::from_utf8(&buffer[pos..]) {
        out.push_str(text);
    }
}

/// The Postgres type a value binds as, for
/// [`cache_keyed_sql`]'s signature. Must stay in lockstep with
/// `super::bind_value`: every distinct bound type needs a distinct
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
    fn cache_key_run_length_encodes_repeated_types() {
        // A 100-key IN list signs as one run, not 100 names.
        let hundred: Vec<Value> = (0..100).map(Value::I64).collect();
        assert_eq!(
            cache_keyed_sql("SELECT * FROM t WHERE id IN ($1)", &hundred),
            "SELECT * FROM t WHERE id IN ($1)\n/*relora:params=int8*100*/"
        );
        // Runs break on type change and resume after it;
        // distinct sequences never collide.
        let mixed = [
            Value::I64(1),
            Value::I64(2),
            Value::I32(3),
            Value::I64(4),
            Value::Null,
            Value::Null,
        ];
        assert_eq!(
            cache_keyed_sql("SELECT 1", &mixed),
            "SELECT 1\n/*relora:params=int8*2,int4,int8,null*2*/"
        );
        assert_ne!(
            cache_keyed_sql("SELECT 1", &[Value::I64(1), Value::I64(2)]),
            cache_keyed_sql("SELECT 1", &[Value::I64(1)])
        );
        assert_ne!(
            cache_keyed_sql("SELECT 1", &[Value::I64(1), Value::I32(2), Value::I64(3)]),
            cache_keyed_sql("SELECT 1", &[Value::I64(1), Value::I64(2), Value::I32(3)])
        );
        // Array types run-length encode with their brackets
        // intact, distinct from the scalar type.
        let arrays = [
            Value::array(ArrayElementType::I64, vec![]).unwrap(),
            Value::array(ArrayElementType::I64, vec![]).unwrap(),
        ];
        assert_eq!(
            cache_keyed_sql("SELECT 1", &arrays),
            "SELECT 1\n/*relora:params=int8[]*2*/"
        );
        // The run count is a count, never a value.
        let secret: Vec<Value> = (0..3).map(|_| Value::I64(41)).collect();
        assert!(!cache_keyed_sql("SELECT 1", &secret).contains("41"));
    }
}

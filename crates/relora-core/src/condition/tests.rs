//! Condition rendering tests.

use super::*;
use crate::error::Error;

fn cmp(column: &'static str, op: Op, value: Value) -> Condition {
    Condition::Comparison { column, op, value }
}

#[test]
fn renders_comparison_with_bound_param() {
    let mut params = Vec::new();
    let mut out = String::new();
    cmp("age", Op::Gt, Value::I32(18))
        .write_sql(&mut out, &mut params)
        .unwrap();
    assert_eq!(out, "\"age\" > $1");
    assert_eq!(params, vec![Value::I32(18)]);
}

#[test]
fn placeholder_numbering_continues_from_existing_params() {
    let mut params = vec![Value::Text("x".to_owned())];
    let mut out = String::new();
    cmp("age", Op::Eq, Value::I32(1))
        .write_sql(&mut out, &mut params)
        .unwrap();
    assert_eq!(out, "\"age\" = $2");
    assert_eq!(params.len(), 2);
}

#[test]
fn composites_are_parenthesized() {
    let cond = cmp("a", Op::Eq, Value::I64(1))
        .or(cmp("b", Op::Eq, Value::I64(2)))
        .and(
            Condition::IsNull {
                column: "deleted_at",
                negated: false,
            }
            .negate(),
        );
    let mut params = Vec::new();
    let mut out = String::new();
    cond.write_sql(&mut out, &mut params).unwrap();
    assert_eq!(
        out,
        "((\"a\" = $1 OR \"b\" = $2) AND (NOT \"deleted_at\" IS NULL))"
    );
    assert_eq!(params.len(), 2);
}

#[test]
fn in_list_and_empty_in() {
    let mut params = Vec::new();
    let mut out = String::new();
    Condition::In {
        column: "id",
        values: vec![Value::I64(1), Value::I64(2), Value::I64(3)],
    }
    .write_sql(&mut out, &mut params)
    .unwrap();
    assert_eq!(out, "\"id\" IN ($1, $2, $3)");

    let mut params = Vec::new();
    let mut out = String::new();
    Condition::In {
        column: "id",
        values: vec![],
    }
    .write_sql(&mut out, &mut params)
    .unwrap();
    assert_eq!(out, "FALSE");
    assert_eq!(params.len(), 0);
}

#[test]
fn null_equality_and_in_list_render_is_null() {
    let mut params = Vec::new();
    let mut out = String::new();
    cmp("nickname", Op::Eq, Value::Null)
        .write_sql(&mut out, &mut params)
        .unwrap();
    assert_eq!(out, "\"nickname\" IS NULL");
    assert_eq!(params.len(), 0);

    let mut out = String::new();
    cmp("nickname", Op::Ne, Value::Null)
        .write_sql(&mut out, &mut params)
        .unwrap();
    assert_eq!(out, "\"nickname\" IS NOT NULL");
    assert_eq!(params.len(), 0);

    let mut params = Vec::new();
    let mut out = String::new();
    Condition::In {
        column: "nickname",
        values: vec![Value::Text("a".to_owned()), Value::Null],
    }
    .write_sql(&mut out, &mut params)
    .unwrap();
    assert_eq!(out, "(\"nickname\" IN ($1) OR \"nickname\" IS NULL)");
    assert_eq!(params, vec![Value::Text("a".to_owned())]);

    let mut params = Vec::new();
    let mut out = String::new();
    Condition::In {
        column: "nickname",
        values: vec![Value::Null, Value::Null],
    }
    .write_sql(&mut out, &mut params)
    .unwrap();
    assert_eq!(out, "\"nickname\" IS NULL");
    assert_eq!(params.len(), 0);
}

#[test]
fn in_list_param_budget_guard() {
    let render = |count: usize, preseeded: usize| {
        let mut params = vec![Value::I64(0); preseeded];
        let mut out = String::new();
        let values = (0..count)
            .map(|i| Value::I64(i64::try_from(i).unwrap()))
            .collect();
        Condition::In {
            column: "id",
            values,
        }
        .write_sql(&mut out, &mut params)
        .map(|()| params.len())
    };
    // Exactly at the budget renders; one over is InvalidQuery.
    assert_eq!(render(MAX_IN_PARAMS, 0).unwrap(), MAX_IN_PARAMS);
    let err = render(MAX_IN_PARAMS + 1, 0).unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    // Parameters already bound by earlier conditions count.
    assert!(render(MAX_IN_PARAMS, 1).is_err());
    assert_eq!(render(MAX_IN_PARAMS - 1, 1).unwrap(), MAX_IN_PARAMS);
    // NULL entries render as IS NULL and bind nothing.
    let mut params = Vec::new();
    let mut out = String::new();
    Condition::In {
        column: "id",
        values: vec![Value::Null; MAX_IN_PARAMS + 1],
    }
    .write_sql(&mut out, &mut params)
    .unwrap();
    assert_eq!(out, "\"id\" IS NULL");
    assert_eq!(params.len(), 0);
}

#[test]
fn write_all_joins_with_and() {
    let conds = vec![
        cmp("a", Op::Eq, Value::Bool(true)),
        Condition::IsNull {
            column: "b",
            negated: true,
        },
    ];
    let mut params = Vec::new();
    let sql = Condition::write_all(&conds, &mut params).unwrap();
    assert_eq!(sql, "\"a\" = $1 AND \"b\" IS NOT NULL");
    assert_eq!(Condition::write_all(&[], &mut params).unwrap(), "");
}

#[test]
fn invalid_identifier_is_rejected() {
    let mut params = Vec::new();
    let mut out = String::new();
    let err = cmp("a\"; DROP TABLE users; --", Op::Eq, Value::I64(1))
        .write_sql(&mut out, &mut params)
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }));
}

#[test]
fn order_renders() {
    let order = Order {
        column: "created_at",
        direction: Direction::Desc,
    };
    assert_eq!(order.to_sql().unwrap(), "\"created_at\" DESC");
}

#[test]
fn sqlite_ilike_lowers_both_sides() {
    let mut params = Vec::new();
    let mut out = String::new();
    cmp("email", Op::ILike, Value::Text("%@EXAMPLE.com".to_owned()))
        .write_sql_for(Dialect::Sqlite, &mut out, &mut params)
        .unwrap();
    assert_eq!(out, "LOWER(\"email\") LIKE LOWER(?) ESCAPE '\\'");
    assert_eq!(params.len(), 1);
    // Postgres rendering is unchanged.
    let mut params = Vec::new();
    let mut out = String::new();
    cmp("email", Op::ILike, Value::Text("%@EXAMPLE.com".to_owned()))
        .write_sql(&mut out, &mut params)
        .unwrap();
    assert_eq!(out, "\"email\" ILIKE $1 ESCAPE '\\'");
}

#[test]
fn in_list_interleaved_nulls_keep_bound_order() {
    // NULLs anywhere in the list render as one OR IS NULL;
    // bound values keep their relative order and placeholder
    // numbering continues from pre-seeded params.
    let mut params = vec![Value::I64(99)];
    let mut out = String::new();
    Condition::In {
        column: "id",
        values: vec![
            Value::Null,
            Value::I64(1),
            Value::Null,
            Value::I64(2),
            Value::Null,
        ],
    }
    .write_sql(&mut out, &mut params)
    .unwrap();
    assert_eq!(out, "(\"id\" IN ($2, $3) OR \"id\" IS NULL)");
    assert_eq!(params, vec![Value::I64(99), Value::I64(1), Value::I64(2)]);
    // SQLite placeholders stay positional.
    let mut params = Vec::new();
    let mut out = String::new();
    Condition::In {
        column: "id",
        values: vec![Value::I64(1), Value::I64(2)],
    }
    .write_sql_for(Dialect::Sqlite, &mut out, &mut params)
    .unwrap();
    assert_eq!(out, "\"id\" IN (?, ?)");
}

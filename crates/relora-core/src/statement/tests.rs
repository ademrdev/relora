//! Unit tests for statement builders.

use super::*;
use crate::condition::Op;
use crate::meta::{ColumnFlags, ColumnMeta};

const COLUMNS: &[ColumnMeta] = &[
    ColumnMeta::with_flags(
        "id",
        "id",
        ColumnFlags::PRIMARY_KEY.union(ColumnFlags::GENERATED),
    ),
    ColumnMeta::with_flags("email", "email", ColumnFlags::UNIQUE),
    ColumnMeta::new("age", "age"),
    ColumnMeta::with_flags("updated_at", "updated_at", ColumnFlags::UPDATED_AT),
    ColumnMeta::with_flags(
        "deleted_at",
        "deleted_at",
        ColumnFlags::NULLABLE.union(ColumnFlags::SOFT_DELETE),
    ),
    ColumnMeta::with_flags("version", "version", ColumnFlags::VERSION),
];
const TABLE: TableMeta = TableMeta {
    name: "users",
    columns: COLUMNS,
};

fn id_eq(id: i64) -> Condition {
    Condition::Comparison {
        column: "id",
        op: Op::Eq,
        value: Value::I64(id),
    }
}

#[test]
fn lock_rendering_and_conflict() {
    let lock = Lock {
        update: true,
        skip_locked: true,
        no_wait: false,
        origin: LockOrigin::User,
    };
    assert_eq!(
        lock.to_sql_for(Dialect::Postgres).unwrap(),
        "FOR UPDATE SKIP LOCKED"
    );
    let share = Lock {
        update: false,
        skip_locked: false,
        no_wait: true,
        origin: LockOrigin::User,
    };
    assert_eq!(
        share.to_sql_for(Dialect::Postgres).unwrap(),
        "FOR SHARE NOWAIT"
    );
    let bad = Lock {
        update: true,
        skip_locked: true,
        no_wait: true,
        origin: LockOrigin::User,
    };
    assert!(bad.to_sql_for(Dialect::Postgres).is_err());
}

#[test]
fn update_with_bumps() {
    let mut assignments = vec![Assignment::Param("age", Value::I32(3))];
    assignments.extend(bump_assignments(&TABLE));
    let (sql, params) =
        update_assignments_sql(Dialect::Postgres, &TABLE, &assignments, &[id_eq(7)], true).unwrap();
    assert_eq!(
        sql,
        "UPDATE \"users\" SET \"age\" = $1, \"updated_at\" = NOW(), \
         \"version\" = \"users\".\"version\" + 1 WHERE \"id\" = $2 RETURNING \
         \"id\", \"email\", \"age\", \"updated_at\", \"deleted_at\", \"version\""
    );
    assert_eq!(params, vec![Value::I32(3), Value::I64(7)]);
    // Unknown and duplicate assignment columns are rejected.
    assert!(
        update_assignments_sql(
            Dialect::Postgres,
            &TABLE,
            &[Assignment::Param("nope", Value::Null)],
            &[],
            false
        )
        .is_err()
    );
    assert!(
        update_assignments_sql(
            Dialect::Postgres,
            &TABLE,
            &[
                Assignment::Param("age", Value::I32(1)),
                Assignment::Now("age"),
            ],
            &[],
            false
        )
        .is_err()
    );
}

#[test]
fn insert_many_union_with_default_cells() {
    let rows = vec![
        vec![
            ("email", Value::Text("a@b.c".to_owned())),
            ("age", Value::I32(1)),
        ],
        vec![("email", Value::Text("d@e.f".to_owned()))],
    ];
    let (sql, params) = insert_many_sql(Dialect::Postgres, &TABLE, &rows).unwrap();
    assert_eq!(
        sql,
        "INSERT INTO \"users\" (\"email\", \"age\") VALUES ($1, $2), ($3, DEFAULT) \
         RETURNING \"id\", \"email\", \"age\", \"updated_at\", \"deleted_at\", \"version\""
    );
    assert_eq!(params.len(), 3);
    assert!(insert_many_sql(Dialect::Postgres, &TABLE, &[]).is_err());
    assert!(insert_many_sql(Dialect::Postgres, &TABLE, &[vec![]]).is_err());
}

#[test]
fn upsert_partial_predicate_and_excluded() {
    let values = vec![
        ("email", Value::Text("a@b.c".to_owned())),
        ("age", Value::I32(1)),
    ];
    let (sql, _) = upsert_sql(
        Dialect::Postgres,
        &TABLE,
        &values,
        "email",
        &ConflictAction::DoNothing,
    )
    .unwrap();
    assert_eq!(
        sql,
        "INSERT INTO \"users\" (\"email\", \"age\") VALUES ($1, $2) \
         ON CONFLICT (\"email\") WHERE \"deleted_at\" IS NULL DO NOTHING \
         RETURNING \"id\", \"email\", \"age\", \"updated_at\", \"deleted_at\", \"version\""
    );
    let action = ConflictAction::DoUpdate(vec![
        Assignment::Excluded("age"),
        Assignment::Now("updated_at"),
        Assignment::Increment("version"),
    ]);
    let (sql, params) = upsert_sql(Dialect::Postgres, &TABLE, &values, "email", &action).unwrap();
    assert!(
        sql.contains(
            "DO UPDATE SET \"age\" = EXCLUDED.\"age\", \"updated_at\" = NOW(), \
             \"version\" = \"users\".\"version\" + 1 RETURNING"
        ),
        "{sql}"
    );
    assert_eq!(params.len(), 2);
    assert!(
        upsert_sql(
            Dialect::Postgres,
            &TABLE,
            &values,
            "nope",
            &ConflictAction::DoNothing
        )
        .is_err()
    );
}

#[test]
fn count_exists_and_unknown_condition_column() {
    let (sql, _) = count_sql(Dialect::Postgres, &TABLE, &[id_eq(1)]).unwrap();
    assert_eq!(sql, "SELECT COUNT(*) FROM \"users\" WHERE \"id\" = $1");
    let (sql, params) = exists_sql(Dialect::Postgres, &TABLE, &[]).unwrap();
    assert_eq!(sql, "SELECT 1 FROM \"users\" LIMIT $1");
    assert_eq!(params, vec![Value::I64(1)]);
    let foreign = Condition::Comparison {
        column: "other_table_col",
        op: Op::Eq,
        value: Value::I64(1),
    };
    assert!(count_sql(Dialect::Postgres, &TABLE, &[foreign]).is_err());
}

#[test]
fn sqlite_locking_user_error_internal_omitted() {
    let user = Lock {
        update: true,
        skip_locked: false,
        no_wait: false,
        origin: LockOrigin::User,
    };
    let err = user.to_sql_for(Dialect::Sqlite).unwrap_err();
    assert!(err.to_string().contains("not supported on sqlite"), "{err}");
    let internal = Lock {
        origin: LockOrigin::Internal,
        ..user
    };
    assert_eq!(internal.to_sql_for(Dialect::Sqlite).unwrap(), "");
}

#[test]
fn sqlite_update_binds_now_and_placeholders() {
    let mut assignments = vec![Assignment::Param("age", Value::I32(3))];
    assignments.extend(bump_assignments(&TABLE));
    let (sql, params) =
        update_assignments_sql(Dialect::Sqlite, &TABLE, &assignments, &[id_eq(7)], true).unwrap();
    assert_eq!(
        sql,
        "UPDATE \"users\" SET \"age\" = ?, \"updated_at\" = ?, \
         \"version\" = \"users\".\"version\" + 1 WHERE \"id\" = ? RETURNING \
         \"id\", \"email\", \"age\", \"updated_at\", \"deleted_at\", \"version\""
    );
    assert!(matches!(params[1], Value::Timestamp(_)));
}

#[test]
fn sqlite_insert_many_omitted_column_is_error() {
    let rows = vec![
        vec![("email", Value::Text("a@b.c".to_owned()))],
        vec![("age", Value::I32(3))],
    ];
    assert!(insert_many_sql(Dialect::Sqlite, &TABLE, &rows).is_err());
    // Same column set renders fine with ? placeholders.
    let rows = vec![
        vec![("email", Value::Text("a@b.c".to_owned()))],
        vec![("email", Value::Text("d@e.f".to_owned()))],
    ];
    let (sql, _) = insert_many_sql(Dialect::Sqlite, &TABLE, &rows).unwrap();
    assert!(sql.contains("VALUES (?), (?)"), "{sql}");
}

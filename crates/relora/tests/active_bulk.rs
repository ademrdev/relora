//! Active Record and bulk/upsert SQL generation against a
//! capturing stub executor.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{NewTag, NewUser, Stub, Tag, UpdateTag, UpdateUser, User, new_user, sample_user};
use relora::Model as DeriveModel;
use relora::core::{Column, ColumnMeta, Error, Value};

const COLUMNS: &str = "\"id\", \"email\", \"nickname\", \"age\", \"created_at\", \"updated_at\", \"deleted_at\", \"version\"";

#[tokio::test]
async fn insert_returning_and_defaults_omitted() {
    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 18)]);
    let user = User::insert(&stub, new_user("ada@x.io")).await.unwrap();
    assert_eq!(user.id, 7);
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        format!(
            "INSERT INTO \"relora_p2_users\" (\"email\", \"nickname\") \
             VALUES ($1, $2) RETURNING {COLUMNS}"
        ),
        "defaulted age and managed columns are omitted"
    );
    assert_eq!(
        params,
        vec![Value::Text("ada@x.io".to_owned()), Value::Null]
    );
}

#[tokio::test]
async fn find_and_find_by_unique_exclude_trashed() {
    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 18)]);
    assert!(User::find(&stub, 7).await.unwrap().is_some());
    let (sql, params) = stub.call(0);
    assert!(
        sql.contains("WHERE \"id\" = $1 AND \"deleted_at\" IS NULL LIMIT $2"),
        "{sql}"
    );
    assert_eq!(params, vec![Value::I64(7), Value::I64(2)]);

    let stub = Stub::with_users(&[]);
    let err = User::find_or_fail(&stub, 99).await.unwrap_err();
    assert!(
        matches!(err, Error::NotFound { ref table } if table == "relora_p2_users"),
        "{err:?}"
    );

    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 18)]);
    User::find_by_email(&stub, "ada@x.io").await.unwrap();
    let (sql, _) = stub.call(0);
    assert!(
        sql.contains("WHERE \"email\" = $1 AND \"deleted_at\" IS NULL LIMIT $2"),
        "find_by_unique respects soft-delete: {sql}"
    );
}

#[tokio::test]
async fn update_bumps_and_conflict_on_missing() {
    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 19)]);
    User::update(
        &stub,
        7,
        UpdateUser {
            nickname: Some(None),
            age: Some(19),
            ..UpdateUser::default()
        },
    )
    .await
    .unwrap();
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        format!(
            "UPDATE \"relora_p2_users\" SET \"nickname\" = $1, \"age\" = $2, \
             \"updated_at\" = NOW(), \"version\" = \"relora_p2_users\".\"version\" + 1 \
             WHERE \"id\" = $3 AND \"deleted_at\" IS NULL RETURNING {COLUMNS}"
        )
    );
    assert_eq!(
        params,
        vec![Value::Null, Value::I32(19), Value::I64(7)],
        "tri-state NULL is a bound NULL"
    );

    // No RETURNING row (missing/trashed) is a Conflict naming the pk.
    let stub = Stub::with_users(&[]);
    let err = User::update(&stub, 42, UpdateUser::default())
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::Conflict { ref table, ref id }
            if table == "relora_p2_users" && id == "42"),
        "{err:?}"
    );
}

#[tokio::test]
async fn save_checks_version_and_never_writes_managed_lifecycle() {
    let mut user = sample_user(7, "ada@x.io", 18);
    user.nickname = Some("ada".to_owned());
    // Even mutated lifecycle fields on self are never written.
    user.created_at = relora::jiff::Timestamp::from_second(1_800_000_000).unwrap();
    let stub = Stub::with_users(&[user.clone()]);
    user.save(&stub).await.unwrap();
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        format!(
            "UPDATE \"relora_p2_users\" SET \"email\" = $1, \"nickname\" = $2, \
             \"age\" = $3, \"updated_at\" = NOW(), \
             \"version\" = \"relora_p2_users\".\"version\" + 1 \
             WHERE \"id\" = $4 AND \"version\" = $5 AND \"deleted_at\" IS NULL \
             RETURNING {COLUMNS}"
        ),
        "created_at/deleted_at are not assigned; trashed rows never match"
    );
    assert_eq!(params[4], Value::I64(3), "version check binds self version");
    assert_eq!(params.len(), 5);

    // Stale version: no row updated -> Conflict.
    let stub = Stub::with_users(&[]);
    let err = user.save(&stub).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");

    // Saving a trashed instance conflicts (the IS NULL guard
    // matches no row) instead of resurrecting it.
    let mut trashed = sample_user(7, "ada@x.io", 18);
    trashed.deleted_at = Some(relora::jiff::Timestamp::from_second(1_700_000_200).unwrap());
    let stub = Stub::with_users(&[]);
    let err = trashed.save(&stub).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");
    let (sql, _) = stub.call(0);
    assert!(sql.contains("\"deleted_at\" IS NULL"), "{sql}");
    assert!(!sql.contains("SET \"deleted_at\""), "{sql}");
}

#[tokio::test]
async fn delete_force_restore_sql() {
    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 18)]);
    User::delete_by_id(&stub, 7).await.unwrap();
    let (sql, _) = stub.call(0);
    assert_eq!(
        sql,
        format!(
            "UPDATE \"relora_p2_users\" SET \"deleted_at\" = NOW(), \
             \"updated_at\" = NOW(), \"version\" = \"relora_p2_users\".\"version\" + 1 \
             WHERE \"id\" = $1 AND \"deleted_at\" IS NULL RETURNING {COLUMNS}"
        )
    );

    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 18)]);
    sample_user(7, "ada@x.io", 18)
        .force_delete(&stub)
        .await
        .unwrap();
    let (sql, _) = stub.call(0);
    assert_eq!(
        sql,
        format!("DELETE FROM \"relora_p2_users\" WHERE \"id\" = $1 RETURNING {COLUMNS}"),
        "force delete has no trashed filter"
    );

    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 18)]);
    User::restore_by_id(&stub, 7).await.unwrap();
    let (sql, _) = stub.call(0);
    assert!(
        sql.contains(
            "SET \"deleted_at\" = NULL, \"updated_at\" = NOW(), \
             \"version\" = \"relora_p2_users\".\"version\" + 1 \
             WHERE \"id\" = $1 AND \"deleted_at\" IS NOT NULL"
        ),
        "{sql}"
    );

    // Restore on a non-soft model is InvalidQuery; delete there is hard.
    let stub = Stub::default();
    let err = Tag::restore_by_id(&stub, 1).await.unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

#[tokio::test]
async fn insert_many_empty_multirow_and_chunking() {
    // Empty: no query at all.
    let stub = Stub::default();
    let inserted = User::insert_many(&stub, vec![]).await.unwrap();
    assert_eq!(inserted.len(), 0);
    assert_eq!(stub.call_count(), 0);

    // Differing omitted defaults become DEFAULT cells.
    let stub = Stub::with_users(&[sample_user(1, "a@x.io", 18), sample_user(2, "b@x.io", 30)]);
    let mut with_age = new_user("b@x.io");
    with_age.age = Some(30);
    let inserted = User::insert_many(&stub, vec![new_user("a@x.io"), with_age])
        .await
        .unwrap();
    assert_eq!(inserted.len(), 2);
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        format!(
            "INSERT INTO \"relora_p2_users\" (\"email\", \"nickname\", \"age\") \
             VALUES ($1, $2, DEFAULT), ($3, $4, $5) RETURNING {COLUMNS}"
        )
    );
    assert_eq!(params.len(), 5);

    // 1,001 rows chunk into 1,000 + 1 statements.
    let stub = Stub::default();
    // Queue one RETURNING row per supplied row (1000 + 1):
    // insert_many validates the count inside the atomic
    // boundary (audit2 medium).
    let returned: Vec<User> = (0..1001)
        .map(|i| sample_user(i + 1, &format!("u{i}@x.io"), 18))
        .collect();
    stub.queue_users(&returned[..1000]);
    stub.queue_users(&returned[1000..]);
    let rows: Vec<NewUser> = (0..1001).map(|i| new_user(&format!("u{i}@x.io"))).collect();
    User::insert_many(&stub, rows).await.unwrap();
    assert_eq!(stub.call_count(), 2);
    let (_, first_params) = stub.call(0);
    assert_eq!(first_params.len(), 2000, "1000 rows x 2 bound columns");
}

#[tokio::test]
async fn upsert_all_modes() {
    // do_nothing: partial-index predicate, Option result.
    let stub = Stub::with_users(&[]);
    let none = User::insert_on_conflict(&stub, new_user("ada@x.io"), User::EMAIL)
        .do_nothing()
        .await
        .unwrap();
    assert!(none.is_none());
    let (sql, _) = stub.call(0);
    assert_eq!(
        sql,
        format!(
            "INSERT INTO \"relora_p2_users\" (\"email\", \"nickname\") VALUES ($1, $2) \
             ON CONFLICT (\"email\") WHERE \"deleted_at\" IS NULL DO NOTHING \
             RETURNING {COLUMNS}"
        )
    );

    // do_update with a partial update + bumps.
    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 41)]);
    User::insert_on_conflict(&stub, new_user("ada@x.io"), User::EMAIL)
        .do_update(UpdateUser {
            age: Some(41),
            ..UpdateUser::default()
        })
        .await
        .unwrap();
    let (sql, params) = stub.call(0);
    assert!(
        sql.contains(
            "ON CONFLICT (\"email\") WHERE \"deleted_at\" IS NULL \
             DO UPDATE SET \"age\" = $3, \"updated_at\" = NOW(), \
             \"version\" = \"relora_p2_users\".\"version\" + 1 RETURNING"
        ),
        "{sql}"
    );
    assert_eq!(params[2], Value::I32(41));

    // do_update_excluded: inserted columns from EXCLUDED, conflict
    // column excluded from the SET list.
    let mut proposed = new_user("ada@x.io");
    proposed.nickname = Some("ada".to_owned());
    proposed.age = Some(41);
    let stub = Stub::with_users(&[sample_user(7, "ada@x.io", 41)]);
    User::insert_on_conflict(&stub, proposed, User::EMAIL)
        .do_update_excluded()
        .await
        .unwrap();
    let (sql, _) = stub.call(0);
    assert!(
        sql.contains(
            "DO UPDATE SET \"nickname\" = EXCLUDED.\"nickname\", \
             \"age\" = EXCLUDED.\"age\", \"updated_at\" = NOW(), \
             \"version\" = \"relora_p2_users\".\"version\" + 1 RETURNING"
        ),
        "{sql}"
    );

    // A column constant from another model is rejected.
    let foreign: Column<User, String> = Column::new(ColumnMeta::new("label", "label"));
    let stub = Stub::default();
    let err = User::insert_on_conflict(&stub, new_user("ada@x.io"), foreign)
        .do_nothing()
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
}

/// Primary-key-only model with a generated key: save has nothing
/// to set and must not self-assign the generated key.
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p2_only_ids")]
pub struct OnlyId {
    /// Generated primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
}

/// Generated key plus version only: save applies the version
/// bump alone (with the optimistic-lock check).
#[derive(Debug, Clone, PartialEq, DeriveModel)]
#[relora(table = "relora_p2_versioned")]
pub struct Versioned {
    /// Generated primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Optimistic-lock version.
    #[relora(version)]
    pub version: i64,
}

#[tokio::test]
async fn save_nothing_to_set_verifies_existence() {
    // Existing row: SELECT ... FOR UPDATE, no UPDATE, and above
    // all no `SET "id" = $n` self-assignment of the generated key
    // (Postgres rejects updating GENERATED ALWAYS columns).
    let stub = Stub::default();
    stub.queue_rows(vec![vec![Value::I64(7)]]);
    let saved = OnlyId { id: 7 }.save(&stub).await.unwrap();
    assert_eq!(saved.id, 7);
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        "SELECT \"id\" FROM \"relora_p2_only_ids\" WHERE \"id\" = $1 LIMIT $2 FOR UPDATE"
    );
    assert_eq!(params, vec![Value::I64(7), Value::I64(2)]);

    // Missing row: Conflict, exactly like an UPDATE matching none.
    let stub = Stub::default();
    stub.queue_rows(vec![]);
    let err = OnlyId { id: 99 }.save(&stub).await.unwrap_err();
    assert!(
        matches!(err, Error::Conflict { ref table, ref id }
            if table == "relora_p2_only_ids" && id == "99"),
        "{err:?}"
    );

    // Version-only model: the bump alone is the UPDATE, guarded
    // by the stored version.
    let stub = Stub::default();
    stub.queue_rows(vec![vec![Value::I64(7), Value::I64(4)]]);
    let saved = Versioned { id: 7, version: 3 }.save(&stub).await.unwrap();
    assert_eq!(saved.version, 4);
    let (sql, params) = stub.call(0);
    assert_eq!(
        sql,
        "UPDATE \"relora_p2_versioned\" SET \"version\" = \
         \"relora_p2_versioned\".\"version\" + 1 WHERE \"id\" = $1 \
         AND \"version\" = $2 RETURNING \"id\", \"version\""
    );
    assert_eq!(params, vec![Value::I64(7), Value::I64(3)]);
}

#[tokio::test]
async fn upsert_nothing_to_set_returns_existing_unchanged() {
    // Tag has no managed bumps. do_update with an empty update:
    // DO NOTHING, then SELECT ... FOR UPDATE of the existing row.
    let stub = Stub::default();
    stub.queue_rows(vec![]); // insert conflicts, returns nothing
    stub.queue_rows(vec![vec![Value::I64(7), Value::Text("ada".to_owned())]]);
    let row = Tag::insert_on_conflict(
        &stub,
        NewTag {
            label: "ada".to_owned(),
        },
        Tag::LABEL,
    )
    .do_update(UpdateTag::default())
    .await
    .unwrap();
    assert_eq!(row.id, 7);
    let (sql, _) = stub.call(0);
    assert!(sql.contains("ON CONFLICT (\"label\") DO NOTHING"), "{sql}");
    let (sql, params) = stub.call(1);
    assert_eq!(
        sql,
        "SELECT \"id\", \"label\" FROM \"relora_p2_tags\" \
         WHERE \"label\" = $1 LIMIT $2 FOR UPDATE"
    );
    assert_eq!(params[0], Value::Text("ada".to_owned()));

    // do_update_excluded with only the conflict column proposed
    // takes the same path (no EXCLUDED self-assignment).
    let stub = Stub::default();
    stub.queue_rows(vec![vec![Value::I64(8), Value::Text("grace".to_owned())]]);
    let row = Tag::insert_on_conflict(
        &stub,
        NewTag {
            label: "grace".to_owned(),
        },
        Tag::LABEL,
    )
    .do_update_excluded()
    .await
    .unwrap();
    assert_eq!(row.id, 8, "fresh insert returns the inserted row");
    assert_eq!(stub.call_count(), 1);
    let (sql, _) = stub.call(0);
    assert!(sql.contains("DO NOTHING"), "{sql}");
    assert!(!sql.contains("EXCLUDED"), "{sql}");

    // Conflict on the generated pk with nothing to set: the
    // proposed key is unknown client-side, so a non-generated
    // column is self-assigned from the stored row in one
    // statement (never `SET "id" = EXCLUDED."id"`).
    let stub = Stub::default();
    stub.queue_rows(vec![vec![Value::I64(7), Value::Text("ada".to_owned())]]);
    Tag::insert_on_conflict(
        &stub,
        NewTag {
            label: "ada".to_owned(),
        },
        Tag::ID,
    )
    .do_update(UpdateTag::default())
    .await
    .unwrap();
    let (sql, _) = stub.call(0);
    assert!(
        sql.contains("ON CONFLICT (\"id\") DO UPDATE SET \"label\" = \"relora_p2_tags\".\"label\""),
        "{sql}"
    );

    // Primary-key-only generated model: nothing settable and the
    // conflicting row cannot be identified -> InvalidQuery, and
    // no statement runs.
    let stub = Stub::default();
    let err = OnlyId::insert_on_conflict(&stub, NewOnlyId {}, OnlyId::ID)
        .do_update_excluded()
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert_eq!(stub.call_count(), 0);
}

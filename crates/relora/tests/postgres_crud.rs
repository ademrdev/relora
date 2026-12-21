//! Phase 2 CRUD lifecycle against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it): insert/find/
//! update/save conflict, soft-delete lifecycle, bulk, upsert,
//! builder writes, LIKE escaping, and row locking.
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{UpdateUser, User, new_user, pg_setup, pg_teardown};
use relora::Database;
use relora::core::Error;

/// Audit5: both tests in this binary share the
/// `relora_p2_users` table (plus `relora_p2_tags` /
/// `relora_p2_only_ids` / the skip trigger) through
/// `pg_setup`'s drop-and-recreate, so running them in
/// parallel races setup, data, and teardown against each
/// other. Serialize them on this lock, held from setup
/// through teardown; other test binaries run sequentially
/// under cargo, so no cross-binary lock is needed.
static PG_SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn crud_soft_delete_bulk_upsert_and_locking() {
    let _serial = PG_SERIAL.lock().await;
    let Some(db) = pg_setup().await else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let result = run(&db).await;
    pg_teardown(db).await;
    result.unwrap();
}

async fn run(db: &Database) -> relora::Result<()> {
    // Insert: defaults and managed columns come back via RETURNING.
    let ada = User::insert(db, new_user("ada@x.io")).await?;
    assert!(ada.id > 0);
    assert_eq!(ada.age, 18, "database default applied");
    assert_eq!(ada.version, 1);
    assert!(ada.deleted_at.is_none());
    assert!(ada.updated_at >= ada.created_at);

    let mut grace_new = new_user("grace@x.io");
    grace_new.nickname = Some("g".to_owned());
    grace_new.age = Some(85);
    let grace = User::insert(db, grace_new).await?;

    // Find paths.
    assert_eq!(User::find(db, ada.id).await?.unwrap().email, "ada@x.io");
    assert_eq!(
        User::find_by_email(db, "grace@x.io").await?.unwrap().id,
        grace.id
    );
    assert!(User::find(db, 999_999).await?.is_none());
    let err = User::find_or_fail(db, 999_999).await.unwrap_err();
    assert!(matches!(err, Error::NotFound { .. }), "{err:?}");

    // Duplicate live email violates the partial unique index.
    let err = User::insert(db, new_user("ada@x.io")).await.unwrap_err();
    assert!(err.is_unique_violation(), "{err:?}");
    assert!(!err.to_string().contains("ada@x.io"), "sanitized: {err}");

    // Partial update with tri-state NULL; version bumps.
    let updated = User::update(
        db,
        grace.id,
        UpdateUser {
            nickname: Some(None),
            age: Some(86),
            ..UpdateUser::default()
        },
    )
    .await?;
    assert_eq!(updated.nickname, None, "Some(None) sets NULL");
    assert_eq!(updated.age, 86);
    assert_eq!(updated.version, grace.version + 1);
    assert!(updated.updated_at >= grace.updated_at);

    // Save with version check; stale copy conflicts. A mutated
    // created_at on self is never written back.
    let mut ada_edit = ada.clone();
    ada_edit.nickname = Some("ada".to_owned());
    ada_edit.created_at = relora::jiff::Timestamp::from_second(1_800_000_000).unwrap();
    let saved = ada_edit.save(db).await?;
    assert_eq!(saved.created_at, ada.created_at, "created_at immutable");
    assert_eq!(saved.version, ada.version + 1);
    assert_eq!(saved.nickname.as_deref(), Some("ada"));
    let err = ada_edit.save(db).await.unwrap_err();
    assert!(
        matches!(err, Error::Conflict { ref id, .. } if id == &ada.id.to_string()),
        "stale version must conflict: {err:?}"
    );

    // LIKE contains escapes wildcards in user input.
    let mut tricky = new_user("tricky@x.io");
    tricky.nickname = Some("100%_sure\\".to_owned());
    User::insert(db, tricky).await?;
    let hits = User::query()
        .filter(User::NICKNAME.contains("%_"))
        .fetch_all(db)
        .await?;
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].email, "tricky@x.io");
    let hits = User::query()
        .filter(User::NICKNAME.contains("%x"))
        .fetch_all(db)
        .await?;
    assert!(hits.is_empty(), "escaped % must not act as wildcard");

    soft_delete_lifecycle(db, &saved).await?;
    bulk_and_upsert(db).await?;
    builder_writes(db).await?;
    locking(db).await?;
    Ok(())
}

/// Soft-delete, restore, re-insert same email, force delete.
async fn soft_delete_lifecycle(db: &Database, ada: &User) -> relora::Result<()> {
    let trashed = User::delete_by_id(db, ada.id).await?;
    assert!(trashed.deleted_at.is_some());
    assert_eq!(trashed.version, ada.version + 1);

    // Invisible by default everywhere.
    assert!(User::find(db, ada.id).await?.is_none());
    assert!(User::find_by_email(db, "ada@x.io").await?.is_none());
    assert_eq!(
        User::query().filter(User::ID.eq(ada.id)).count(db).await?,
        0
    );
    assert!(!User::query().filter(User::ID.eq(ada.id)).exists(db).await?);
    // Visible with explicit scopes.
    assert_eq!(
        User::query()
            .with_trashed()
            .filter(User::ID.eq(ada.id))
            .count(db)
            .await?,
        1
    );
    let only = User::query().only_trashed().fetch_all(db).await?;
    assert_eq!(only.len(), 1);
    assert_eq!(only[0].id, ada.id);

    // Writes against the trashed row conflict — including save()
    // of the trashed instance, which must not resurrect it.
    let err = User::update(db, ada.id, UpdateUser::default())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");
    let mut trashed_edit = trashed.clone();
    trashed_edit.nickname = Some("zombie".to_owned());
    let err = trashed_edit.save(db).await.unwrap_err();
    assert!(
        matches!(err, Error::Conflict { .. }),
        "save trashed: {err:?}"
    );
    assert!(User::find(db, ada.id).await?.is_none(), "still trashed");
    let err = User::delete_by_id(db, ada.id).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");

    // Restore, then restoring again conflicts.
    let restored = trashed.restore(db).await?;
    assert!(restored.deleted_at.is_none());
    assert_eq!(restored.version, trashed.version + 1);
    assert!(User::find(db, ada.id).await?.is_some());
    let err = User::restore_by_id(db, ada.id).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");

    // Delete again; the same email can be re-registered because
    // the unique index is partial over live rows.
    restored.delete(db).await?;
    let ada2 = User::insert(db, new_user("ada@x.io")).await?;
    assert_ne!(ada2.id, ada.id);
    assert_eq!(
        User::find_by_email(db, "ada@x.io").await?.unwrap().id,
        ada2.id
    );

    // Force-delete the trashed original; again conflicts.
    let gone = User::force_delete_by_id(db, ada.id).await?;
    assert_eq!(gone.id, ada.id);
    assert_eq!(
        User::query()
            .with_trashed()
            .filter(User::ID.eq(ada.id))
            .count(db)
            .await?,
        0
    );
    let err = User::force_delete_by_id(db, ada.id).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");
    Ok(())
}

/// `insert_many` (empty, mixed defaults) and all upsert modes.
async fn bulk_and_upsert(db: &Database) -> relora::Result<()> {
    let empty = User::insert_many(db, vec![]).await?;
    assert_eq!(empty.len(), 0);

    let mut with_age = new_user("bulk2@x.io");
    with_age.age = Some(30);
    let inserted = User::insert_many(
        db,
        vec![new_user("bulk1@x.io"), with_age, new_user("bulk3@x.io")],
    )
    .await?;
    assert_eq!(inserted.len(), 3);
    let ages: Vec<i32> = inserted.iter().map(|u| u.age).collect();
    assert_eq!(ages, vec![18, 30, 18], "omitted age uses the default");

    // do_nothing on a live conflict returns None, row unchanged.
    let none = User::insert_on_conflict(db, new_user("bulk1@x.io"), User::EMAIL)
        .do_nothing()
        .await?;
    assert!(none.is_none());

    // do_update applies the partial update and bumps version.
    let before = User::find_by_email(db, "bulk1@x.io").await?.unwrap();
    let after = User::insert_on_conflict(db, new_user("bulk1@x.io"), User::EMAIL)
        .do_update(UpdateUser {
            age: Some(41),
            ..UpdateUser::default()
        })
        .await?;
    assert_eq!(after.id, before.id);
    assert_eq!(after.age, 41);
    assert_eq!(after.version, before.version + 1);

    // do_update_excluded takes proposed values.
    let mut proposed = new_user("bulk1@x.io");
    proposed.nickname = Some("b1".to_owned());
    proposed.age = Some(42);
    let after = User::insert_on_conflict(db, proposed, User::EMAIL)
        .do_update_excluded()
        .await?;
    assert_eq!(after.nickname.as_deref(), Some("b1"));
    assert_eq!(after.age, 42);
    assert_eq!(after.version, before.version + 2);

    // Upsert inserts when there is no conflict; a trashed row with
    // the same email does not block insertion.
    let fresh = User::insert_on_conflict(db, new_user("fresh@x.io"), User::EMAIL)
        .do_nothing()
        .await?;
    assert!(fresh.is_some());
    let fresh = fresh.unwrap();
    fresh.delete(db).await?;
    let reborn = User::insert_on_conflict(db, new_user("fresh@x.io"), User::EMAIL)
        .do_nothing()
        .await?;
    assert!(reborn.is_some(), "trashed row must not block upsert insert");
    assert_ne!(reborn.unwrap().id, fresh.id);
    Ok(())
}

/// Guarded builder update/delete/`force_delete`.
async fn builder_writes(db: &Database) -> relora::Result<()> {
    // Guard: unfiltered builder writes are rejected.
    let err = User::query()
        .update(db, UpdateUser::default())
        .await
        .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    let err = User::query().delete(db).await.unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");

    // Filtered builder update bumps version on every matched row.
    let before = User::find_by_email(db, "bulk2@x.io").await?.unwrap();
    let affected = User::query()
        .filter(User::EMAIL.like("bulk%@x.io"))
        .update(
            db,
            UpdateUser {
                age: Some(50),
                ..UpdateUser::default()
            },
        )
        .await?;
    assert_eq!(affected, 3);
    let after = User::find_by_email(db, "bulk2@x.io").await?.unwrap();
    assert_eq!(after.age, 50);
    assert_eq!(after.version, before.version + 1);

    // Builder soft delete, then purge trash with force_delete.
    let affected = User::query()
        .filter(User::EMAIL.like("bulk%@x.io"))
        .delete(db)
        .await?;
    assert_eq!(affected, 3);
    assert_eq!(
        User::query()
            .filter(User::EMAIL.like("bulk%@x.io"))
            .count(db)
            .await?,
        0
    );
    let purged = User::query()
        .only_trashed()
        .filter(User::EMAIL.like("bulk%@x.io"))
        .force_delete(db)
        .await?;
    assert_eq!(purged, 3);
    assert_eq!(
        User::query()
            .with_trashed()
            .filter(User::EMAIL.like("bulk%@x.io"))
            .count(db)
            .await?,
        0
    );
    Ok(())
}

/// Row locking inside transactions, including contention behavior.
async fn locking(db: &Database) -> relora::Result<()> {
    let target = User::find_by_email(db, "grace@x.io").await?.unwrap();

    // All locking syntaxes execute inside a transaction.
    db.transaction(async |tx| {
        let locked = User::query()
            .filter(User::ID.eq(target.id))
            .for_update()
            .fetch_one(tx)
            .await?;
        assert_eq!(locked.id, target.id);
        User::query()
            .filter(User::ID.eq(target.id))
            .for_share()
            .fetch_one(tx)
            .await?;
        Ok(())
    })
    .await?;

    // Contention: tx1 holds FOR UPDATE; tx2 SKIP LOCKED sees no
    // row, NOWAIT errors, plain FOR SHARE would block (not tested).
    let tx1 = db.begin().await?;
    User::query()
        .filter(User::ID.eq(target.id))
        .for_update()
        .fetch_one(&tx1)
        .await?;
    let tx2 = db.begin().await?;
    let skipped = User::query()
        .filter(User::ID.eq(target.id))
        .skip_locked()
        .fetch_optional(&tx2)
        .await?;
    assert!(skipped.is_none(), "locked row is skipped");
    let err = User::query()
        .filter(User::ID.eq(target.id))
        .no_wait()
        .fetch_optional(&tx2)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "NOWAIT errors: {err:?}");
    assert!(err.is_retryable());
    tx2.rollback().await?;
    tx1.commit().await?;

    // After commit the row is lockable again.
    let tx3 = db.begin().await?;
    let locked = User::query()
        .filter(User::ID.eq(target.id))
        .no_wait()
        .fetch_one(&tx3)
        .await?;
    assert_eq!(locked.id, target.id);
    tx3.commit().await?;

    run_nothing_to_set(db).await
}

/// Primary-key-only model with a generated key (save/upsert have
/// nothing to set).
#[derive(Debug, Clone, PartialEq, relora::Model)]
#[relora(table = "relora_p2_only_ids")]
pub struct OnlyId {
    /// Generated primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
}

async fn run_nothing_to_set(db: &Database) -> relora::Result<()> {
    for ddl in [
        "DROP TABLE IF EXISTS relora_p2_only_ids",
        "CREATE TABLE relora_p2_only_ids \
         (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY)",
        "DROP TABLE IF EXISTS relora_p2_tags",
        "CREATE TABLE relora_p2_tags \
         (id BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY, \
          label TEXT NOT NULL UNIQUE)",
    ] {
        db.raw_execute(relora::core::AssertSqlSafe(ddl), vec![])
            .await?;
    }

    // save() on a pk-only generated model verifies existence
    // (self-assigning the identity column would be a database
    // error); a missing row conflicts.
    let inserted = OnlyId::insert(db, NewOnlyId {}).await?;
    let saved = inserted.save(db).await?;
    assert_eq!(saved.id, inserted.id);
    let err = OnlyId { id: 999_999 }.save(db).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");

    // Upsert with nothing to set returns the existing row
    // unchanged, and inserts when there is no conflict.
    let first = common::Tag::insert_on_conflict(
        db,
        common::NewTag {
            label: "ada".to_owned(),
        },
        common::Tag::LABEL,
    )
    .do_update(common::UpdateTag::default())
    .await?;
    let again = common::Tag::insert_on_conflict(
        db,
        common::NewTag {
            label: "ada".to_owned(),
        },
        common::Tag::LABEL,
    )
    .do_update_excluded()
    .await?;
    assert_eq!(again.id, first.id, "existing row returned unchanged");
    assert_eq!(again.label, "ada");
    for drop in [
        "DROP TABLE IF EXISTS relora_p2_only_ids",
        "DROP TABLE IF EXISTS relora_p2_tags",
    ] {
        db.raw_execute(relora::core::AssertSqlSafe(drop), vec![])
            .await?;
    }
    Ok(())
}

/// Audit2 medium (Postgres): `insert_many` count validation
/// runs inside the atomic boundary. A `BEFORE INSERT`
/// trigger returning `NULL` silently skips one row; that is
/// a short-count error with nothing persisted, on the pool
/// and inside a transaction (outer work survives).
#[tokio::test]
async fn insert_many_trigger_skip_rolls_back() {
    let _serial = PG_SERIAL.lock().await;
    let Some(db) = pg_setup().await else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let result = insert_many_trigger_skip(&db).await;
    let _ = db
        .raw_execute(
            relora::core::AssertSqlSafe("DROP FUNCTION IF EXISTS relora_skip_one() CASCADE"),
            vec![],
        )
        .await;
    pg_teardown(db).await;
    result.unwrap();
}

async fn insert_many_trigger_skip(db: &Database) -> relora::Result<()> {
    for statement in [
        "CREATE FUNCTION relora_skip_one() RETURNS trigger AS $$ \
         BEGIN \
           IF NEW.email = 'skip@x.io' THEN RETURN NULL; END IF; \
           RETURN NEW; \
         END; $$ LANGUAGE plpgsql",
        "CREATE TRIGGER relora_skip_one BEFORE INSERT ON relora_p2_users \
         FOR EACH ROW EXECUTE FUNCTION relora_skip_one()",
    ] {
        db.raw_execute(relora::core::AssertSqlSafe(statement), vec![])
            .await?;
    }
    let err = User::insert_many(db, vec![new_user("kept@x.io"), new_user("skip@x.io")])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert_eq!(User::query().count(db).await?, 0);

    // Inside a transaction: only the batch rolls back.
    let tx = db.begin().await?;
    User::insert(&tx, new_user("outer@x.io")).await?;
    let err = User::insert_many(&tx, vec![new_user("batch@x.io"), new_user("skip@x.io")])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    User::insert(&tx, new_user("after@x.io")).await?;
    tx.commit().await?;
    assert_eq!(User::query().count(db).await?, 2);
    Ok(())
}

//! SQLite parity: builder filters/pagination, Active Record
//! CRUD with soft-delete/timestamps/version conflict, bulk and
//! upsert, transactions/savepoints, streaming, and locking
//! errors — the Phase 2 surface, on in-memory SQLite.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{Post, UpdateUser, User, new_user, new_user_full, setup};
use relora_core::{AssertSqlSafe, Error, Value};
use relora_sqlite::TxOptions;

#[tokio::test]
async fn builder_filters_like_ilike_in_and_null_ordering() {
    let db = setup().await;
    User::insert_many(
        &db,
        vec![
            new_user_full("ada@example.com", "Ada", 36),
            new_user_full("grace@example.com", "Grace", 85),
            new_user("alan@example.com"),
        ],
    )
    .await
    .unwrap();

    let adults = User::query()
        .filter(User::AGE.ge(36))
        .order_by(User::AGE.desc())
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(adults.len(), 2);
    assert_eq!(adults[0].email, "grace@example.com");

    // LIKE is case-sensitive (case_sensitive_like=ON);
    // ILIKE folds ASCII via LOWER.
    let case_sensitive = User::query()
        .filter(User::EMAIL.like("%@EXAMPLE.com"))
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(case_sensitive.len(), 0);
    let case_insensitive = User::query()
        .filter(User::EMAIL.ilike("%@EXAMPLE.com"))
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(case_insensitive.len(), 3);

    let in_list = User::query()
        .filter(User::AGE.in_list(vec![18, 36]))
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(in_list.len(), 2);

    // NULL nicknames sort last on ASC, matching Postgres.
    let ordered = User::query()
        .order_by(User::NICKNAME.asc())
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(ordered[0].nickname.as_deref(), Some("Ada"));
    assert_eq!(ordered[2].nickname, None);

    assert_eq!(User::query().count(&db).await.unwrap(), 3);
    assert!(
        User::query()
            .filter(User::EMAIL.eq("ada@example.com".to_owned()))
            .exists(&db)
            .await
            .unwrap()
    );
    // Offset without limit renders LIMIT -1 OFFSET ?.
    let skipped = User::query()
        .order_by(User::ID.asc())
        .offset(2)
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(skipped.len(), 1);
}

#[tokio::test]
async fn offset_and_cursor_pagination() {
    let db = setup().await;
    let rows: Vec<_> = (0..25)
        .map(|i| new_user_full(&format!("u{i:02}@example.com"), "n", i))
        .collect();
    User::insert_many(&db, rows).await.unwrap();

    let page = User::query()
        .order_by(User::AGE.asc())
        .page(&db, 10, 2)
        .await
        .unwrap();
    assert_eq!(page.total, 25);
    assert_eq!(page.items.len(), 10);
    assert_eq!(page.items[0].age, 10);
    assert!(page.has_next_page());

    let first = User::query()
        .order_by(User::AGE.asc())
        .cursor_page(&db, 10, None)
        .await
        .unwrap();
    assert_eq!(first.items.len(), 10);
    let cursor = first.next_cursor.clone().unwrap();
    let second = User::query()
        .order_by(User::AGE.asc())
        .cursor_page(&db, 10, Some(&cursor))
        .await
        .unwrap();
    assert_eq!(second.items[0].age, 10);
    let third = User::query()
        .order_by(User::AGE.asc())
        .cursor_page(&db, 10, second.next_cursor.as_deref())
        .await
        .unwrap();
    assert_eq!(third.items.len(), 5);
    assert!(third.next_cursor.is_none());
}

#[tokio::test]
async fn active_record_crud_soft_delete_version_conflict() {
    let db = setup().await;
    let ada = User::insert(&db, new_user_full("ada@example.com", "Ada", 36))
        .await
        .unwrap();
    assert!(ada.id > 0);
    assert_eq!(ada.version, 1);
    assert!(ada.deleted_at.is_none());

    let found = User::find(&db, ada.id).await.unwrap().unwrap();
    assert_eq!(found.email, "ada@example.com");
    let by_email = User::find_by_email(&db, "ada@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_email.id, ada.id);

    // Update bumps version and updated_at (client-stamped).
    let updated = User::update(
        &db,
        ada.id,
        UpdateUser {
            age: Some(37),
            ..UpdateUser::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(updated.age, 37);
    assert_eq!(updated.version, 2);
    assert!(updated.updated_at >= ada.updated_at);

    // Optimistic lock: saving the stale copy conflicts.
    let mut stale = ada.clone();
    stale.age = 99;
    let err = stale.save(&db).await.unwrap_err();
    assert!(matches!(err, Error::Conflict { .. }), "{err:?}");

    // Soft delete hides the row; restore brings it back.
    let deleted = updated.delete(&db).await.unwrap();
    assert!(deleted.deleted_at.is_some());
    assert!(User::find(&db, ada.id).await.unwrap().is_none());
    assert_eq!(User::query().count(&db).await.unwrap(), 0);
    assert_eq!(User::query().only_trashed().count(&db).await.unwrap(), 1);
    let restored = User::restore_by_id(&db, ada.id).await.unwrap();
    assert!(restored.deleted_at.is_none());
    assert!(User::find(&db, ada.id).await.unwrap().is_some());

    // Unique violation maps to a typed constraint error.
    let err = User::insert(&db, new_user("ada@example.com"))
        .await
        .unwrap_err();
    assert!(err.is_unique_violation(), "{err:?}");
}

#[tokio::test]
async fn bulk_insert_heterogeneous_defaults_and_upsert() {
    let db = setup().await;
    // Rows omit different defaulted columns: SQLite grouping
    // by column set must still apply defaults per row.
    let inserted = User::insert_many(
        &db,
        vec![
            new_user("a@example.com"),
            new_user_full("b@example.com", "Bee", 44),
            new_user("c@example.com"),
        ],
    )
    .await
    .unwrap();
    assert_eq!(inserted.len(), 3);
    assert_eq!(inserted[0].age, 18);
    assert_eq!(inserted[1].age, 44);
    assert_eq!(inserted[2].age, 18);

    // Upsert do_nothing / do_update / do_update_excluded.
    let none = User::insert_on_conflict(&db, new_user("a@example.com"), User::EMAIL)
        .do_nothing()
        .await
        .unwrap();
    assert!(none.is_none());
    let updated =
        User::insert_on_conflict(&db, new_user_full("a@example.com", "Ay", 50), User::EMAIL)
            .do_update(UpdateUser {
                age: Some(51),
                ..UpdateUser::default()
            })
            .await
            .unwrap();
    assert_eq!(updated.age, 51);
    assert_eq!(updated.version, 2);
    let excluded =
        User::insert_on_conflict(&db, new_user_full("a@example.com", "Ay2", 52), User::EMAIL)
            .do_update_excluded()
            .await
            .unwrap();
    assert_eq!(excluded.age, 52);
    assert_eq!(excluded.nickname.as_deref(), Some("Ay2"));
}

#[tokio::test]
async fn transactions_savepoints_and_immediate_mode() {
    let db = setup().await;
    // Closure commit / rollback.
    db.transaction(async |tx| {
        User::insert(tx, new_user("tx@example.com")).await?;
        Ok(())
    })
    .await
    .unwrap();
    let rolled: Result<(), Error> = db
        .transaction(async |tx| {
            User::insert(tx, new_user("gone@example.com")).await?;
            Err(Error::invalid_query("boom"))
        })
        .await;
    assert!(rolled.is_err());
    assert_eq!(User::query().count(&db).await.unwrap(), 1);

    // Savepoint rolls back only its own work; a statement
    // error inside does not abort the outer transaction.
    let mut tx = db.begin_with(TxOptions::immediate()).await.unwrap();
    User::insert(&tx, new_user("outer@example.com"))
        .await
        .unwrap();
    let inner: Result<(), Error> = tx
        .savepoint(async |tx| {
            User::insert(tx, new_user("inner@example.com")).await?;
            // Unique violation inside the savepoint.
            User::insert(tx, new_user("outer@example.com")).await?;
            Ok(())
        })
        .await;
    assert!(inner.is_err());
    User::insert(&tx, new_user("after@example.com"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let emails: Vec<String> = User::query()
        .order_by(User::EMAIL.asc())
        .fetch_all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.email)
        .collect();
    assert_eq!(
        emails,
        vec!["after@example.com", "outer@example.com", "tx@example.com"]
    );
}

#[tokio::test]
async fn streaming_rows_and_early_drop() {
    let db = setup().await;
    let rows: Vec<_> = (0..30)
        .map(|i| new_user(&format!("s{i:02}@example.com")))
        .collect();
    User::insert_many(&db, rows).await.unwrap();

    let mut stream = User::query()
        .order_by(User::ID.asc())
        .fetch_stream(&db)
        .unwrap();
    let mut count = 0;
    while let Some(item) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        item.unwrap();
        count += 1;
    }
    assert_eq!(count, 30);

    // Early drop releases the connection; the pool stays usable.
    let mut stream = User::query().fetch_stream(&db).unwrap();
    let first = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx))
        .await
        .unwrap()
        .unwrap();
    assert!(first.id > 0);
    drop(stream);
    assert_eq!(User::query().count(&db).await.unwrap(), 30);
}

#[tokio::test]
async fn row_locking_is_explicit_error_and_fk_enforced() {
    let db = setup().await;
    let err = User::query().for_update().fetch_all(&db).await.unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert!(err.to_string().contains("sqlite"), "{err}");

    // foreign_keys=ON: orphan post is a constraint error.
    let err = Post::insert(
        &db,
        common::NewPost {
            author_id: 999,
            title: "orphan".to_owned(),
            published: true,
        },
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Constraint(_)), "{err:?}");

    // Raw rows decode by storage class.
    let rows = db
        .raw_fetch_rows(AssertSqlSafe("SELECT 1, 1.5, 'x', x'00ff', NULL"), vec![])
        .await
        .unwrap();
    assert_eq!(
        rows.into_iter().next().unwrap().into_values(),
        vec![
            Value::I64(1),
            Value::F64(1.5),
            Value::Text("x".to_owned()),
            Value::Bytes(vec![0, 255]),
            Value::Null,
        ]
    );
}

#[tokio::test]
async fn file_database_wal_and_busy_timeout_lock_error() {
    use relora_sqlite::{Database, DatabaseOptions};
    use std::time::Duration;

    let dir = std::env::temp_dir().join(format!("relora-sqlite-parity-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("app.db");
    let url = format!("sqlite:{}", path.display());
    let db = Database::connect(&url).await.unwrap();
    let mode = db
        .raw_fetch_rows(AssertSqlSafe("PRAGMA journal_mode"), vec![])
        .await
        .unwrap();
    assert_eq!(
        mode.into_iter().next().unwrap().into_values(),
        vec![Value::Text("wal".to_owned())]
    );
    db.raw_execute(
        AssertSqlSafe(
            "CREATE TABLE users (id INTEGER PRIMARY KEY, email TEXT NOT NULL, \
             nickname TEXT, age INTEGER NOT NULL DEFAULT 18, \
             created_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000000000Z', \
             updated_at TEXT NOT NULL DEFAULT '2026-01-01T00:00:00.000000000Z', \
             deleted_at TEXT, version INTEGER NOT NULL DEFAULT 1)",
        ),
        vec![],
    )
    .await
    .unwrap();

    // Hold the write lock; a second writer with a short
    // busy_timeout gets a retryable LockTimeout, not a hang.
    let tx = db.begin_with(TxOptions::immediate()).await.unwrap();
    User::insert(&tx, new_user("holder@example.com"))
        .await
        .unwrap();
    let other = Database::connect_with(
        &url,
        DatabaseOptions {
            busy_timeout: Duration::from_millis(100),
            ..DatabaseOptions::default()
        },
    )
    .await
    .unwrap();
    let err = User::insert(&other, new_user("waiter@example.com"))
        .await
        .unwrap_err();
    assert!(matches!(err, Error::LockTimeout), "{err:?}");
    assert!(err.is_retryable());
    tx.commit().await.unwrap();
    // After release the same insert succeeds.
    User::insert(&other, new_user("waiter@example.com"))
        .await
        .unwrap();
    db.close().await;
    other.close().await;
    std::fs::remove_dir_all(&dir).unwrap();
}

/// H4 regression: heterogeneous `insert_many` (multiple
/// same-column-set statements on SQLite) is atomic — a unique
/// violation in a later run rolls back earlier runs, both on
/// the pool and inside a transaction (whose outer work and
/// usability survive).
#[tokio::test]
async fn insert_many_heterogeneous_is_atomic() {
    let db = setup().await;
    User::insert(&db, new_user("taken@example.com"))
        .await
        .unwrap();
    // Run 1 (defaults omitted) inserts fine; run 2 (full rows)
    // hits the unique email. Nothing from the call persists.
    let err = User::insert_many(
        &db,
        vec![
            new_user("first@example.com"),
            new_user_full("taken@example.com", "Dup", 40),
            new_user("third@example.com"),
        ],
    )
    .await
    .unwrap_err();
    assert!(err.is_unique_violation(), "{err:?}");
    assert_eq!(User::query().count(&db).await.unwrap(), 1);

    // Inside a transaction the batch is a savepoint: outer
    // work before it survives, the batch does not, and the
    // transaction remains usable.
    let tx = db.begin().await.unwrap();
    User::insert(&tx, new_user("outer@example.com"))
        .await
        .unwrap();
    let err = User::insert_many(
        &tx,
        vec![
            new_user("batch@example.com"),
            new_user_full("taken@example.com", "Dup", 41),
        ],
    )
    .await
    .unwrap_err();
    assert!(err.is_unique_violation(), "{err:?}");
    User::insert(&tx, new_user("after@example.com"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let emails: Vec<String> = User::query()
        .order_by(User::EMAIL.asc())
        .fetch_all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|u| u.email)
        .collect();
    assert_eq!(
        emails,
        vec![
            "after@example.com",
            "outer@example.com",
            "taken@example.com"
        ]
    );
}

/// Audit2 medium: `insert_many` count/decode validation
/// runs inside the atomic boundary. A `RAISE(IGNORE)`
/// trigger silently skipping one row is a short-count
/// error with nothing persisted (not a short `Ok`), and a
/// `RETURNING` value that fails model decoding rolls the
/// batch back instead of leaving rows behind the `Err`.
#[tokio::test]
async fn insert_many_short_count_and_decode_roll_back() {
    let db = setup().await;
    db.raw_execute(
        AssertSqlSafe(
            "CREATE TRIGGER skip_one BEFORE INSERT ON users \
             WHEN NEW.email = 'skip@example.com' \
             BEGIN SELECT RAISE(IGNORE); END",
        ),
        vec![],
    )
    .await
    .unwrap();
    let err = User::insert_many(
        &db,
        vec![new_user("kept@example.com"), new_user("skip@example.com")],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert_eq!(User::query().count(&db).await.unwrap(), 0);

    // Inside a transaction the short count rolls back only
    // the batch; outer work survives and stays usable.
    let tx = db.begin().await.unwrap();
    User::insert(&tx, new_user("outer@example.com"))
        .await
        .unwrap();
    let err = User::insert_many(
        &tx,
        vec![new_user("batch@example.com"), new_user("skip@example.com")],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    User::insert(&tx, new_user("after@example.com"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(User::query().count(&db).await.unwrap(), 2);

    // Decode failure: a drifted schema whose age default is
    // text the model cannot decode as i32. The whole batch
    // rolls back, including the row that decoded fine had
    // it been alone in an earlier statement.
    let drifted = relora_sqlite::Database::in_memory().await.unwrap();
    drifted
        .raw_execute(
            AssertSqlSafe(
                "CREATE TABLE users (\
                    id INTEGER PRIMARY KEY, \
                    email TEXT NOT NULL, \
                    nickname TEXT, \
                    age TEXT NOT NULL DEFAULT 'not-a-number', \
                    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), \
                    updated_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')), \
                    deleted_at TEXT, \
                    version INTEGER NOT NULL DEFAULT 1)",
            ),
            vec![],
        )
        .await
        .unwrap();
    let err = User::insert_many(
        &drifted,
        vec![new_user("one@example.com"), new_user("two@example.com")],
    )
    .await
    .unwrap_err();
    assert!(matches!(err, Error::Decode { .. }), "{err:?}");
    assert_eq!(User::query().count(&drifted).await.unwrap(), 0);
    drifted.close().await;
    db.close().await;
}

//! Offset and keyset pagination against a real Postgres, gated by
//! `RELORA_TEST_DATABASE_URL` (no-op pass without it).
#![cfg(feature = "postgres")]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use common::{User, new_user, pg_setup, pg_teardown};
use relora::Database;

#[tokio::test]
async fn offset_and_cursor_pagination() {
    let Some(db) = pg_setup().await else {
        eprintln!("RELORA_TEST_DATABASE_URL not set; skipping");
        return;
    };
    let result = run(&db).await;
    pg_teardown(db).await;
    result.unwrap();
}

async fn run(db: &Database) -> relora::Result<()> {
    // Ten users with tied ages so tie-breaking matters.
    let ages = [30, 30, 30, 20, 20, 40, 40, 10, 10, 10];
    let mut rows = Vec::new();
    for (i, age) in ages.iter().enumerate() {
        let mut new = new_user(&format!("u{i}@x.io"));
        new.age = Some(*age);
        rows.push(new);
    }
    User::insert_many(db, rows).await?;

    // Reference order: age DESC, email ASC, id ASC (tie-breaker).
    let reference: Vec<i64> = User::query()
        .order_by(User::AGE.desc())
        .order_by(User::EMAIL.asc())
        .fetch_all(db)
        .await?
        .iter()
        .map(|u| u.id)
        .collect();
    assert_eq!(reference.len(), 10);

    // Offset pages reconstruct the reference order exactly.
    let mut collected = Vec::new();
    for page_no in 1..=4 {
        let page = User::query()
            .order_by(User::AGE.desc())
            .order_by(User::EMAIL.asc())
            .page(db, 3, page_no)
            .await?;
        assert_eq!(page.total, 10);
        assert_eq!(page.total_pages(), 4);
        collected.extend(page.items.iter().map(|u| u.id));
    }
    assert_eq!(collected, reference);
    // Beyond the end: empty items, total still reported.
    let page = User::query().page(db, 3, 99).await?;
    assert_eq!(page.items.len(), 0);
    assert_eq!(page.total, 10);
    assert!(!page.has_next_page());

    // Keyset pages (mixed directions) reconstruct the same order.
    let mut collected = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = User::query()
            .order_by(User::AGE.desc())
            .order_by(User::EMAIL.asc())
            .cursor_page(db, 3, cursor.as_deref())
            .await?;
        collected.extend(page.items.iter().map(|u| u.id));
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(collected, reference);

    // Keyset stability: inserting a row that sorts before the
    // cursor does not shift or duplicate later pages.
    let first = User::query()
        .order_by(User::AGE.desc())
        .order_by(User::EMAIL.asc())
        .cursor_page(db, 4, None)
        .await?;
    let mut collected: Vec<i64> = first.items.iter().map(|u| u.id).collect();
    let mut early = new_user("early@x.io");
    early.age = Some(99);
    let early = User::insert(db, early).await?;
    let mut cursor = first.next_cursor;
    while let Some(current) = cursor {
        let page = User::query()
            .order_by(User::AGE.desc())
            .order_by(User::EMAIL.asc())
            .cursor_page(db, 4, Some(&current))
            .await?;
        collected.extend(page.items.iter().map(|u| u.id));
        cursor = page.next_cursor;
    }
    assert_eq!(collected, reference, "early insert must not disturb paging");
    assert!(!collected.contains(&early.id));

    // Default cursor order is primary-key ascending; filters and
    // soft-delete scope apply to both pagination kinds.
    early.delete(db).await?;
    let page = User::query().page(db, 100, 1).await?;
    assert_eq!(page.total, 10, "trashed row excluded from total");
    let page = User::query().with_trashed().page(db, 100, 1).await?;
    assert_eq!(page.total, 11);
    let page = User::query()
        .filter(User::AGE.ge(30))
        .cursor_page(db, 100, None)
        .await?;
    assert_eq!(page.items.len(), 5);
    assert!(page.next_cursor.is_none());
    let ids: Vec<i64> = page.items.iter().map(|u| u.id).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "default cursor order is pk ascending");
    Ok(())
}

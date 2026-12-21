//! Join check groups for `postgres_joins` (split by
//! domain; see `main.rs` for models/schema/seed).

use super::*;

/// Inner/left relation joins and the right soft-delete
/// scope.
pub(super) async fn inner_left_checks(db: &Database, seed: &Seed) -> relora::Result<()> {
    // Inner: only live authors with live posts; Ada's
    // trashed post, Grace (no posts), Linus (only a trashed
    // post), and the trashed author all drop out.
    let pairs = Author::query()
        .inner_join(Author::POSTS)
        .order_by_left(Author::ID.asc())
        .order_by_right(Post::ID.asc())
        .fetch_all(db)
        .await?;
    let got: Vec<(i64, i64)> = pairs.iter().map(|(a, p)| (a.id, p.id)).collect();
    assert_eq!(
        got,
        vec![
            (seed.ada, seed.rust_post),
            (seed.ada, seed.cooking_post),
            (seed.ada, seed.wrong_org_post),
        ]
    );
    // Same-named columns decode from the correct side.
    assert_eq!(pairs[0].0.email, "ada@example.com");
    assert_eq!(pairs[0].1.title, "rust tips");
    assert_eq!(pairs[0].1.author_id, seed.ada);

    // Left: Grace and Linus survive with None. Linus is the
    // key case: his only post is trashed, so the right
    // soft-delete filter makes it not match (None) instead
    // of eliminating Linus or returning the trashed post.
    let pairs = Author::query()
        .left_join(Author::POSTS)
        .order_by_left(Author::ID.asc())
        .order_by_right(Post::ID.asc())
        .fetch_all(db)
        .await?;
    let got: Vec<(i64, Option<i64>)> = pairs
        .iter()
        .map(|(a, p)| (a.id, p.as_ref().map(|post| post.id)))
        .collect();
    assert_eq!(
        got,
        vec![
            (seed.ada, Some(seed.rust_post)),
            (seed.ada, Some(seed.cooking_post)),
            (seed.ada, Some(seed.wrong_org_post)),
            (seed.grace, None),
            (seed.linus, None),
        ]
    );

    // with_trashed_right: trashed posts match and return.
    let pairs = Author::query()
        .left_join(Author::POSTS)
        .with_trashed_right()
        .order_by_left(Author::ID.asc())
        .order_by_right(Post::ID.asc())
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 6);
    assert!(
        pairs.iter().any(|(a, p)| a.id == seed.ada
            && p.as_ref().map(|post| post.id) == Some(seed.trashed_rust_post))
    );
    assert!(pairs.iter().any(|(a, p)| a.id == seed.linus && p.is_some()));

    // only_trashed_right: only trashed posts match; Grace
    // (no posts at all) still survives with None.
    let pairs = Author::query()
        .left_join(Author::POSTS)
        .only_trashed_right()
        .order_by_left(Author::ID.asc())
        .fetch_all(db)
        .await?;
    let got: Vec<(i64, Option<i64>)> = pairs
        .iter()
        .map(|(a, p)| (a.id, p.as_ref().map(|post| post.id)))
        .collect();
    assert_eq!(got.len(), 3);
    assert_eq!(got[0], (seed.ada, Some(seed.trashed_rust_post)));
    assert_eq!(got[1], (seed.grace, None));
    assert_eq!(got[2].0, seed.linus);
    assert!(got[2].1.is_some());

    Ok(())
}

/// The left soft-delete scope and the `belongs_to`
/// direction.
pub(super) async fn scope_and_belongs_to_checks(db: &Database, seed: &Seed) -> relora::Result<()> {
    // Left scope: with_trashed_left resurrects the ghost
    // author (with his live post) in an inner join;
    // only_trashed_left returns just him.
    let pairs = Author::query()
        .inner_join(Author::POSTS)
        .with_trashed_left()
        .filter_right(Post::TITLE.eq("ghost".to_owned()))
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].1.id, seed.trashed_author_post);
    let pairs = Author::query()
        .inner_join(Author::POSTS)
        .only_trashed_left()
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].1.title, "ghost");

    // belongs_to from the post side: inner drops the orphan
    // and the ghost author's post (right side trashed);
    // left keeps both with None author.
    let pairs = Post::query()
        .inner_join(Post::AUTHOR)
        .order_by_left(Post::ID.asc())
        .fetch_all(db)
        .await?;
    let got: Vec<i64> = pairs.iter().map(|(p, _)| p.id).collect();
    assert_eq!(
        got,
        vec![seed.rust_post, seed.cooking_post, seed.wrong_org_post]
    );
    let pairs = Post::query()
        .left_join(Post::AUTHOR)
        .order_by_left(Post::ID.asc())
        .fetch_all(db)
        .await?;
    let by_post: Vec<(i64, Option<i64>)> = pairs
        .iter()
        .map(|(p, a)| (p.id, a.as_ref().map(|author| author.id)))
        .collect();
    assert!(by_post.contains(&(seed.orphan_post, None)), "{by_post:?}");
    assert!(
        by_post.contains(&(seed.trashed_author_post, None)),
        "{by_post:?}"
    );
    assert!(
        by_post.contains(&(seed.rust_post, Some(seed.ada))),
        "{by_post:?}"
    );
    Ok(())
}

/// `match_filter_right` (ON) vs `filter_right` (WHERE), and
/// filters on both sides at once.
pub(super) async fn filter_semantics_checks(db: &Database, seed: &Seed) -> relora::Result<()> {
    // Match filter: Ada keeps only her rust post; Grace and
    // Linus survive with None (Linus's rust post is trashed,
    // so it does not match either).
    let pairs = Author::query()
        .left_join(Author::POSTS)
        .match_filter_right(Post::TITLE.contains("rust"))
        .order_by_left(Author::ID.asc())
        .fetch_all(db)
        .await?;
    let got: Vec<(i64, Option<i64>)> = pairs
        .iter()
        .map(|(a, p)| (a.id, p.as_ref().map(|post| post.id)))
        .collect();
    assert_eq!(
        got,
        vec![
            (seed.ada, Some(seed.rust_post)),
            (seed.grace, None),
            (seed.linus, None),
        ]
    );

    // WHERE filter on the right: unmatched left rows are
    // eliminated, exactly as hand-written SQL.
    let pairs = Author::query()
        .left_join(Author::POSTS)
        .filter_right(Post::TITLE.contains("rust"))
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0.id, seed.ada);
    assert_eq!(
        pairs[0].1.as_ref().map(|post| post.id),
        Some(seed.rust_post)
    );

    // Null-tolerant WHERE filter matches unmatched rows.
    let pairs = Author::query()
        .left_join(Author::POSTS)
        .filter_right(Post::TITLE.is_null())
        .order_by_left(Author::ID.asc())
        .fetch_all(db)
        .await?;
    let got: Vec<i64> = pairs.iter().map(|(a, _)| a.id).collect();
    assert_eq!(got, vec![seed.grace, seed.linus]);
    assert!(pairs.iter().all(|(_, p)| p.is_none()));

    // Filters on both sides, base-query filter included.
    let pairs = Author::query()
        .filter(Author::EMAIL.eq("ada@example.com".to_owned()))
        .inner_join(Author::POSTS)
        .filter_left(Author::ORG_ID.eq(1))
        .filter_right(Post::TITLE.eq("cooking".to_owned()))
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].1.id, seed.cooking_post);
    Ok(())
}

/// Explicit equalities (including two at once) and the
/// self-join.
pub(super) async fn explicit_and_self_join_checks(
    db: &Database,
    seed: &Seed,
) -> relora::Result<()> {
    // Two equalities: the wrong-org post no longer matches.
    let pairs = Author::query()
        .inner_join_on(
            Author::ID
                .eq_column(Post::AUTHOR_ID)
                .and(Author::ORG_ID.eq_column(Post::ORG_ID)),
        )
        .order_by_right(Post::ID.asc())
        .fetch_all(db)
        .await?;
    let got: Vec<i64> = pairs.iter().map(|(_, p)| p.id).collect();
    assert_eq!(got, vec![seed.rust_post, seed.cooking_post]);

    // Self-join: CEO has no manager (None), worker's manager
    // is the boss; inner join keeps only the worker.
    let boss = Employee::insert(
        db,
        NewEmployee {
            manager_id: None,
            name: "boss".to_owned(),
        },
    )
    .await?;
    let worker = Employee::insert(
        db,
        NewEmployee {
            manager_id: Some(boss.id),
            name: "worker".to_owned(),
        },
    )
    .await?;
    let pairs = Employee::query()
        .left_join(Employee::MANAGER)
        .order_by_left(Employee::ID.asc())
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].0.id, boss.id);
    assert_eq!(pairs[0].1, None);
    assert_eq!(pairs[1].0.id, worker.id);
    assert_eq!(
        pairs[1].1.as_ref().map(|manager| manager.name.as_str()),
        Some("boss")
    );
    let pairs = Employee::query()
        .inner_join(Employee::MANAGER)
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].0.name, "worker");
    Ok(())
}

/// Ordering/limit/offset, `fetch_one`/`fetch_optional`, count/exists,
/// and transaction execution.
pub(super) async fn terminal_checks(db: &Database, seed: &Seed) -> relora::Result<()> {
    // Right-side ordering with limit/offset over pairs:
    // titles desc are rust tips, other org, cooking.
    let pairs = Author::query()
        .inner_join(Author::POSTS)
        .order_by_right(Post::TITLE.desc())
        .limit(1)
        .offset(1)
        .fetch_all(db)
        .await?;
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].1.id, seed.wrong_org_post);

    // fetch_one / fetch_optional, including MultipleRows for
    // an author with several posts and NotFound.
    let pair = Author::query()
        .filter(Author::ID.eq(seed.grace))
        .left_join(Author::POSTS)
        .fetch_one(db)
        .await?;
    assert_eq!(pair.0.id, seed.grace);
    assert_eq!(pair.1, None);
    let err = Author::query()
        .filter(Author::ID.eq(seed.ada))
        .left_join(Author::POSTS)
        .fetch_one(db)
        .await
        .unwrap_err();
    assert!(matches!(err, Error::MultipleRows { .. }), "{err:?}");
    let none = Author::query()
        .filter(Author::EMAIL.eq("nobody@example.com".to_owned()))
        .left_join(Author::POSTS)
        .fetch_optional(db)
        .await?;
    assert!(none.is_none());

    // Count counts pairs, not distinct authors (3 authors,
    // 5 left-join pairs); exists honors right filters.
    assert_eq!(Author::query().left_join(Author::POSTS).count(db).await?, 5);
    assert_eq!(
        Author::query().inner_join(Author::POSTS).count(db).await?,
        3
    );
    assert!(
        Author::query()
            .inner_join(Author::POSTS)
            .filter_right(Post::TITLE.eq("cooking".to_owned()))
            .exists(db)
            .await?
    );
    assert!(
        !Author::query()
            .inner_join(Author::POSTS)
            .filter_right(Post::TITLE.eq("no such title".to_owned()))
            .exists(db)
            .await?
    );

    // Joins run inside a transaction unchanged.
    db.transaction(async |tx| {
        assert_eq!(Author::query().left_join(Author::POSTS).count(tx).await?, 5);
        let pairs = Author::query()
            .filter(Author::ID.eq(seed.ada))
            .inner_join(Author::POSTS)
            .order_by_right(Post::ID.asc())
            .fetch_all(tx)
            .await?;
        assert_eq!(pairs.len(), 3);
        Ok(())
    })
    .await?;

    // Regression (audit MEDIUM): a matched right row with a
    // NULL primary key (schema without a PK constraint) is a
    // decode error on a left join, never silently None.
    // DDL is transactional in Postgres: drop the PK inside a
    // transaction, insert a NULL-id post, and roll back.
    let grace = seed.grace;
    let result = db
        .transaction(async move |tx| {
            for statement in [
                "ALTER TABLE relora_p4_join_posts \
                 DROP CONSTRAINT relora_p4_join_posts_pkey",
                "ALTER TABLE relora_p4_join_posts \
                 ALTER COLUMN id DROP IDENTITY",
                "ALTER TABLE relora_p4_join_posts \
                 ALTER COLUMN id DROP NOT NULL",
            ] {
                tx.raw_execute(AssertSqlSafe(statement), vec![]).await?;
            }
            let insert = format!(
                "INSERT INTO relora_p4_join_posts \
                 (id, author_id, org_id, title) \
                 VALUES (NULL, {grace}, 1, 'null pk')"
            );
            tx.raw_execute(AssertSqlSafe(&insert), vec![]).await?;
            let err = Author::query()
                .filter(Author::ID.eq(grace))
                .left_join(Author::POSTS)
                .fetch_all(tx)
                .await
                .unwrap_err();
            assert!(matches!(err, Error::Decode { .. }), "{err:?}");
            // Roll everything back (DDL included).
            Err::<(), _>(Error::invalid_query("rollback probe"))
        })
        .await;
    assert!(result.is_err());
    Ok(())
}

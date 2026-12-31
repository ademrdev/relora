---
title: Relations and eager loading
kind: guide
status: accepted
created: 2026-12-31
updated: 2026-12-31
---

# Relations and eager loading

Relations are declared on the struct, never as fields; `foreign_key`
is explicit and keys are database column names. The canonical depth
reference is the rustdoc guide at
<https://docs.rs/relora/latest/relora/guides/relations/index.html>;
this guide covers the working rules.

## Declare

```rust
use relora::Model;

#[derive(Model)]
#[relora(table = "users")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct User {
    #[relora(primary_key, generated)]
    pub id: i64,
    #[relora(unique)]
    pub email: String,
}

#[derive(Model)]
#[relora(table = "posts")]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
#[relora(has_many(name = "comments", target = Comment, foreign_key = "post_id"))]
pub struct Post {
    #[relora(primary_key, generated)]
    pub id: i64,
    pub author_id: i64,
    pub title: String,
}

#[derive(Model)]
#[relora(table = "comments")]
pub struct Comment {
    #[relora(primary_key, generated)]
    pub id: i64,
    pub post_id: i64,
}
```

## Load eagerly with `include` (batched, never N+1)

`include` eager-loads batched — one `IN` query per relation per
level, however many parents — and the loaded set is recorded in the
type, so calling an accessor that was not included is a compile
error, not a hidden query. Accessors come from generated traits
(`UserPostsRelation`, `PostCommentsRelation`) generated next to the
model; import them at call sites in other modules.

```rust
// Fragment, assuming the models above and a Postgres `db`.
async fn run(db: &relora::Database) -> relora::Result<()> {
    // Eager, nested: three queries total, however many users.
    let users = User::query()
        .include(User::POSTS.then(Post::COMMENTS))
        .fetch_all(db)
        .await?;
    for user in &users {
        let comments: usize =
            user.posts().iter().map(|post| post.comments().len()).sum();
        println!("{} posts, {comments} comments", user.posts().len());
    }

    // Lazy: one query for this one user.
    if let Some(user) = users.first() {
        let posts = user.model().posts(db).await?;
        println!("{} posts lazily", posts.len());
    }
    Ok(())
}
```

Lazy accessors (`user.posts(&db).await`) run one query per call and
are the right tool for a single parent; use `include` for lists.
`has_many` lazy access yields `Vec<Loaded<Post>>`;
`has_one`/`belongs_to` yield `Option<Loaded<T>>` (`None` for a null
foreign key, which runs no query, or no matching row; more than one
matching row is an error).

## Rules and limits

- At most eight relations per include level; depth is unbounded.
  Including the same relation twice at one level is unsupported
  (ambiguous accessor; `Error::InvalidQuery` on fetch before any
  query runs) — merge nested relations with `.and(..)`.
- Included and lazy rows are ordered by target primary key;
  soft-deleted targets are excluded. Per-relation
  ordering/limits/filters, relation counts, and including
  soft-deleted targets are deferred.
- Relation names `table` and `relations` are reserved (their
  descriptor constants would shadow `Model::TABLE` /
  `Model::RELATIONS`). Marker and trait types are generated next to
  the model; if one collides with your type, rename the relation.
- Key columns need not share a Rust type across a relation: grouping
  canonicalizes keys as Postgres compares them, and a fetched row
  matching no parent is an error, never silently dropped. Text keys
  group by exact string, so avoid `char(n)` and
  nondeterministic-collation columns as relation keys.
- Descriptors are derive-only and the include-set traits are sealed,
  so an included relation cannot be forged.

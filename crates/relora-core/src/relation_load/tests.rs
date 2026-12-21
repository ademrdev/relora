//! Engine tests with hand-written models and a stub executor:
//! `IN` chunking, metadata validation, and key-map behavior.
//! (User-facing behavior is covered through the derive in
//! `relora`'s `include` tests; this stub exists only to verify
//! core internals, as elsewhere in this crate.)

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Mutex;

use super::*;
use crate::executor::RawRow;
use crate::meta::{ColumnFlags, ColumnMeta, TableMeta};
use crate::sql::Sql;

#[derive(Debug, PartialEq)]
struct User {
    id: i64,
}

#[derive(Debug, PartialEq)]
struct Post {
    id: i64,
    author_id: i64,
}

const POSTS_META: RelationMeta =
    RelationMeta::__from_derive("posts", RelationKind::HasMany, "posts", "author_id", "id");

const COMMENTS_META: RelationMeta = RelationMeta::__from_derive(
    "comments",
    RelationKind::HasMany,
    "comments",
    "post_id",
    "id",
);

/// Marker stub for the comments relation (nested slot type).
struct CommentMarker;
impl crate::relation::RelationMarker for CommentMarker {
    type Slot = Vec<Loaded<Comment>>;
    const META: RelationMeta = COMMENTS_META;
}

#[derive(Debug, PartialEq)]
struct Comment {
    id: i64,
    post_id: i64,
}

impl Model for User {
    type Pk = i64;
    type New = ();
    type Update = ();
    const TABLE: TableMeta = TableMeta {
        name: "users",
        columns: &[ColumnMeta::with_flags("id", "id", ColumnFlags::PRIMARY_KEY)],
    };
    const RELATIONS: &'static [RelationMeta] = &[POSTS_META];

    fn values(&self) -> Vec<Value> {
        vec![Value::I64(self.id)]
    }
    fn from_values(values: Vec<Value>) -> Result<Self> {
        crate::model::check_value_count(&Self::TABLE, &values)?;
        let id = crate::value::FromValue::from_value(
            values.into_iter().next().unwrap_or(Value::Null),
            "id",
        )?;
        Ok(Self { id })
    }
    fn pk_value(&self) -> Value {
        Value::I64(self.id)
    }
    fn new_values(_new: &Self::New) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
    fn update_values(_update: &Self::Update) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
}

impl Model for Post {
    type Pk = i64;
    type New = ();
    type Update = ();
    const TABLE: TableMeta = TableMeta {
        name: "posts",
        columns: &[
            ColumnMeta::with_flags("id", "id", ColumnFlags::PRIMARY_KEY),
            ColumnMeta::new("author_id", "author_id"),
        ],
    };

    const RELATIONS: &'static [RelationMeta] = &[COMMENTS_META];

    fn values(&self) -> Vec<Value> {
        vec![Value::I64(self.id), Value::I64(self.author_id)]
    }
    fn from_values(values: Vec<Value>) -> Result<Self> {
        crate::model::check_value_count(&Self::TABLE, &values)?;
        let mut iter = values.into_iter();
        let id = crate::value::FromValue::from_value(iter.next().unwrap_or(Value::Null), "id")?;
        let author_id =
            crate::value::FromValue::from_value(iter.next().unwrap_or(Value::Null), "author_id")?;
        Ok(Self { id, author_id })
    }
    fn pk_value(&self) -> Value {
        Value::I64(self.id)
    }
    fn new_values(_new: &Self::New) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
    fn update_values(_update: &Self::Update) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
}

impl Model for Comment {
    type Pk = i64;
    type New = ();
    type Update = ();
    const TABLE: TableMeta = TableMeta {
        name: "comments",
        columns: &[
            ColumnMeta::with_flags("id", "id", ColumnFlags::PRIMARY_KEY),
            ColumnMeta::new("post_id", "post_id"),
        ],
    };

    fn values(&self) -> Vec<Value> {
        vec![Value::I64(self.id), Value::I64(self.post_id)]
    }
    fn from_values(values: Vec<Value>) -> Result<Self> {
        crate::model::check_value_count(&Self::TABLE, &values)?;
        let mut iter = values.into_iter();
        let id = crate::value::FromValue::from_value(iter.next().unwrap_or(Value::Null), "id")?;
        let post_id =
            crate::value::FromValue::from_value(iter.next().unwrap_or(Value::Null), "post_id")?;
        Ok(Self { id, post_id })
    }
    fn pk_value(&self) -> Value {
        Value::I64(self.id)
    }
    fn new_values(_new: &Self::New) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
    fn update_values(_update: &Self::Update) -> Vec<(&'static str, Value)> {
        Vec::new()
    }
}

/// Stub executor queuing raw-row results and counting calls.
#[derive(Default)]
struct Stub {
    calls: Mutex<Vec<(String, Vec<Value>)>>,
    queued: Mutex<VecDeque<Vec<Vec<Value>>>>,
}

impl Stub {
    fn queue_posts(&self, posts: &[Post]) {
        self.queued
            .lock()
            .unwrap()
            .push_back(posts.iter().map(Model::values).collect());
    }

    fn queue_comments(&self, comments: &[Comment]) {
        self.queued
            .lock()
            .unwrap()
            .push_back(comments.iter().map(Model::values).collect());
    }
}

impl Executor for Stub {
    fn fetch_models<'a, M: Model + 'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<M>>> + Send + 'a {
        std::future::ready(Ok(Vec::new()))
    }

    fn execute<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = Result<u64>> + Send + 'a {
        std::future::ready(Ok(0))
    }

    fn fetch_scalar_i64<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = Result<Option<i64>>> + Send + 'a {
        std::future::ready(Ok(None))
    }

    fn fetch_rows<'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = Result<Vec<RawRow>>> + Send + 'a {
        self.calls
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        let rows = self.queued.lock().unwrap().pop_front().unwrap_or_default();
        std::future::ready(Ok(rows
            .into_iter()
            .map(|values| {
                RawRow::new(
                    values
                        .into_iter()
                        .enumerate()
                        .map(|(index, value)| (format!("c{index}"), value))
                        .collect(),
                )
            })
            .collect()))
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    use std::task::{Context, Poll};
    let waker = std::task::Waker::noop();
    let mut cx = Context::from_waker(waker);
    let mut future = Box::pin(future);
    match future.as_mut().poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("stub future pended"),
    }
}

#[test]
fn chunking_splits_in_lists() {
    let stub = Stub::default();
    // Chunk size 2 over 3 parents: two queries, grouping intact
    // across chunks.
    stub.queue_posts(&[
        Post {
            id: 10,
            author_id: 1,
        },
        Post {
            id: 11,
            author_id: 2,
        },
    ]);
    stub.queue_posts(&[Post {
        id: 12,
        author_id: 3,
    }]);
    let parents = [User { id: 1 }, User { id: 2 }, User { id: 3 }];
    let erased: &(dyn ErasedExecutor + Send + Sync) = &stub;
    let slots = block_on(load_relation_slots_chunked::<User, Post, ()>(
        POSTS_META,
        POSTS_META,
        &[],
        &parents,
        erased,
        2,
    ))
    .unwrap();
    assert_eq!(stub.calls.lock().unwrap().len(), 2);
    let counts: Vec<usize> = slots
        .iter()
        .map(|slot| slot.downcast_ref::<Vec<Loaded<Post>>>().unwrap().len())
        .collect();
    assert_eq!(counts, vec![1, 1, 1]);
    // Second chunk binds only the remaining key.
    assert_eq!(stub.calls.lock().unwrap()[1].1, vec![Value::I64(3)]);
}

#[test]
fn chunking_preserves_key_order_across_many_chunks() {
    // Seven parents, chunk size 2: four queries binding
    // [1, 2], [3, 4], [5, 6], [7] in first-seen order, with
    // grouping intact. (The chunking consumes the key vector
    // by iterator; this pins the order that preserves.)
    let stub = Stub::default();
    for chunk in [[1_i64, 2], [3, 4], [5, 6]] {
        stub.queue_posts(
            &chunk
                .iter()
                .map(|&author_id| Post {
                    id: author_id * 10,
                    author_id,
                })
                .collect::<Vec<_>>(),
        );
    }
    stub.queue_posts(&[Post {
        id: 70,
        author_id: 7,
    }]);
    let parents: Vec<User> = (1..=7).map(|id| User { id }).collect();
    let erased: &(dyn ErasedExecutor + Send + Sync) = &stub;
    let slots = block_on(load_relation_slots_chunked::<User, Post, ()>(
        POSTS_META,
        POSTS_META,
        &[],
        &parents,
        erased,
        2,
    ))
    .unwrap();
    let bound: Vec<Vec<Value>> = stub
        .calls
        .lock()
        .unwrap()
        .iter()
        .map(|(_, params)| params.clone())
        .collect();
    assert_eq!(
        bound,
        vec![
            vec![Value::I64(1), Value::I64(2)],
            vec![Value::I64(3), Value::I64(4)],
            vec![Value::I64(5), Value::I64(6)],
            vec![Value::I64(7)],
        ]
    );
    let ids: Vec<Vec<i64>> = slots
        .iter()
        .map(|slot| {
            slot.downcast_ref::<Vec<Loaded<Post>>>()
                .unwrap()
                .iter()
                .map(|post| post.id)
                .collect()
        })
        .collect();
    assert_eq!(
        ids,
        vec![
            vec![10],
            vec![20],
            vec![30],
            vec![40],
            vec![50],
            vec![60],
            vec![70]
        ]
    );
}

#[test]
fn nested_loads_once_across_parent_chunks() {
    let stub = Stub::default();
    // Posts fetch in two chunks (chunk size 2, three parents);
    // comments still load in ONE query over all fetched posts.
    stub.queue_posts(&[
        Post {
            id: 10,
            author_id: 1,
        },
        Post {
            id: 11,
            author_id: 2,
        },
    ]);
    stub.queue_posts(&[Post {
        id: 12,
        author_id: 3,
    }]);
    stub.queue_comments(&[
        Comment {
            id: 100,
            post_id: 10,
        },
        Comment {
            id: 101,
            post_id: 12,
        },
    ]);
    let parents = [User { id: 1 }, User { id: 2 }, User { id: 3 }];
    let nested: Vec<Box<dyn RelationLoader<Post>>> =
        vec![Box::new(GenericLoader::<Comment, ()>::new(COMMENTS_META))];
    let erased: &(dyn ErasedExecutor + Send + Sync) = &stub;
    let slots = block_on(load_relation_slots_chunked::<User, Post, (CommentMarker,)>(
        POSTS_META, POSTS_META, &nested, &parents, erased, 2,
    ))
    .unwrap();
    assert_eq!(stub.calls.lock().unwrap().len(), 3, "2 chunks + 1 nested");
    assert_eq!(
        stub.calls.lock().unwrap()[2].1,
        vec![Value::I64(10), Value::I64(11), Value::I64(12)],
        "nested IN spans every chunk's posts"
    );
    let comment_counts: Vec<usize> = slots
        .iter()
        .map(|slot| {
            slot.downcast_ref::<Vec<Loaded<Post, (CommentMarker,)>>>()
                .unwrap()
                .iter()
                .map(|post| {
                    post.relation_slot::<CommentMarker, crate::IncludeZero>()
                        .len()
                })
                .sum()
        })
        .collect();
    assert_eq!(comment_counts, vec![1, 0, 1]);
}

#[test]
fn validate_rejects_undeclared_or_mismatched_metadata() {
    // Not declared on User.
    let undeclared = RelationMeta::__from_derive(
        "comments",
        RelationKind::HasMany,
        "posts",
        "author_id",
        "id",
    );
    assert!(validate::<User, Post>(undeclared, undeclared).is_err());
    // Declared name but tampered key: not the declared metadata.
    let tampered =
        RelationMeta::__from_derive("posts", RelationKind::HasMany, "posts", "editor_id", "id");
    assert!(validate::<User, Post>(tampered, tampered).is_err());
    // Descriptor metadata that does not match its marker is
    // rejected even when the descriptor itself is declared.
    assert!(validate::<User, Post>(POSTS_META, tampered).is_err());
    // Target table mismatch (User as target).
    assert!(validate::<User, User>(POSTS_META, POSTS_META).is_err());
    // The real declaration validates.
    let keys = validate::<User, Post>(POSTS_META, POSTS_META).unwrap();
    assert_eq!(keys.parent_index, 0);
    assert_eq!(keys.target_index, 1);
    assert_eq!(keys.target_pk, "id");
}

#[test]
fn unmatched_fetched_row_is_error_not_dropped() {
    // The stub returns a post for author 99, outside the IN
    // list for parent 1: grouping must error, not drop it.
    let stub = Stub::default();
    stub.queue_posts(&[Post {
        id: 10,
        author_id: 99,
    }]);
    let parents = [User { id: 1 }];
    let erased: &(dyn ErasedExecutor + Send + Sync) = &stub;
    let err = block_on(load_relation_slots_chunked::<User, Post, ()>(
        POSTS_META,
        POSTS_META,
        &[],
        &parents,
        erased,
        60_000,
    ))
    .unwrap_err();
    assert!(matches!(err, Error::InvalidQuery { .. }), "{err:?}");
    assert!(err.to_string().contains("matches no parent"), "{err}");
}

#[test]
fn index_grouping_shares_duplicate_parents_and_keeps_order() {
    // Parents [2, 1, 2, 3]: distinct binds in first-seen
    // order [2, 1, 3]; fetched rows interleaved across groups
    // keep fetch order within each group; the two parents
    // with key 2 share one slot allocation; parent 3 (no
    // posts) loads empty.
    let stub = Stub::default();
    stub.queue_posts(&[
        Post {
            id: 20,
            author_id: 2,
        },
        Post {
            id: 10,
            author_id: 1,
        },
        Post {
            id: 21,
            author_id: 2,
        },
    ]);
    let parents = [
        User { id: 2 },
        User { id: 1 },
        User { id: 2 },
        User { id: 3 },
    ];
    let erased: &(dyn ErasedExecutor + Send + Sync) = &stub;
    let slots = block_on(load_relation_slots_chunked::<User, Post, ()>(
        POSTS_META,
        POSTS_META,
        &[],
        &parents,
        erased,
        60_000,
    ))
    .unwrap();
    assert_eq!(stub.calls.lock().unwrap().len(), 1);
    assert_eq!(
        stub.calls.lock().unwrap()[0].1,
        vec![Value::I64(2), Value::I64(1), Value::I64(3)]
    );
    let ids: Vec<Vec<i64>> = slots
        .iter()
        .map(|slot| {
            slot.downcast_ref::<Vec<Loaded<Post>>>()
                .unwrap()
                .iter()
                .map(|post| post.id)
                .collect()
        })
        .collect();
    assert_eq!(ids, vec![vec![20, 21], vec![10], vec![20, 21], vec![]]);
    assert!(
        Arc::ptr_eq(&slots[0], &slots[2]),
        "duplicate parents share one Arc slot"
    );
    assert!(!Arc::ptr_eq(&slots[0], &slots[1]));
}

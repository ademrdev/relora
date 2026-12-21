//! Relora (path dependency, local 0.1.0) implementation.

use relora::postgres::DatabaseOptions;
use relora::{Database, Model};

use crate::common::{Op, age_for, bulk_row, insert_email, insert_name, pk_for};

/// Bench user; plain model (no soft-delete/version/timestamps) so
/// the schema and semantics match the other libraries exactly.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "users")]
#[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
pub struct User {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Unique email.
    pub email: String,
    /// Display name.
    pub name: String,
    /// Age.
    pub age: i32,
}

/// Bench post.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "posts")]
#[relora(belongs_to(name = "author", target = User, foreign_key = "author_id"))]
pub struct Post {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Author foreign key.
    pub author_id: i64,
    /// Title.
    pub title: String,
    /// Body.
    pub body: String,
}

pub async fn connect(url: &str) -> Database {
    Database::connect_with(
        url,
        DatabaseOptions {
            max_connections: 5,
            min_connections: 1,
            ..DatabaseOptions::default()
        },
    )
    .await
    .expect("relora connect")
}

/// Runs one iteration; returns a checksum contribution that must be
/// identical across libraries for the same op/round/sequence.
pub async fn run(db: &Database, op: Op, seq: usize) -> i64 {
    match op {
        Op::InsertSingle => {
            let user = User::insert(
                db,
                NewUser {
                    email: insert_email(seq),
                    name: insert_name(seq),
                    age: age_for(seq),
                },
            )
            .await
            .expect("relora insert");
            user.id + i64::from(user.age)
        }
        Op::FindByPk => {
            let id = pk_for(seq);
            let user = User::find(db, id)
                .await
                .expect("relora find")
                .expect("seeded user exists");
            assert_eq!(user.id, id);
            user.id + i64::from(user.age) + user.email.len() as i64
        }
        Op::FilteredList => {
            let users = User::query()
                .filter(User::AGE.ge(40))
                .order_by(User::ID.asc())
                .limit(100)
                .fetch_all(db)
                .await
                .expect("relora filtered list");
            assert_eq!(users.len(), 100);
            assert_eq!(users[0].id, 22);
            users.iter().map(|u| u.id).sum()
        }
        Op::UpdateByPk => {
            let id = pk_for(seq);
            let user = User::update(
                db,
                id,
                UpdateUser {
                    age: Some(age_for(seq)),
                    ..UpdateUser::default()
                },
            )
            .await
            .expect("relora update");
            assert_eq!(user.id, id);
            user.id + i64::from(user.age)
        }
        Op::BulkInsert1000 => {
            let rows: Vec<NewUser> = (0..1000)
                .map(|j| {
                    let (email, name, age) = bulk_row(j);
                    NewUser { email, name, age }
                })
                .collect();
            let inserted = User::insert_many(db, rows).await.expect("relora bulk");
            assert_eq!(inserted.len(), 1000);
            inserted.iter().map(|u| u.id).sum()
        }
        Op::EagerLoad => {
            let users = User::query()
                .include(User::POSTS)
                .order_by(User::ID.asc())
                .limit(100)
                .fetch_all(db)
                .await
                .expect("relora eager load");
            assert_eq!(users.len(), 100);
            let mut sum = 0i64;
            for user in &users {
                assert_eq!(user.posts().len(), 10);
                sum += user.id + user.posts().iter().map(|p| p.id).sum::<i64>();
            }
            sum
        }
        Op::AggregateCount => {
            let count = User::query().count(db).await.expect("relora count");
            assert_eq!(count, 10_000);
            count as i64
        }
    }
}

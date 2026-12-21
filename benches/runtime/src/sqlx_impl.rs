//! Raw sqlx 0.9.1 implementation (hand-written SQL, `query_as`).

use sqlx::postgres::{PgPool, PgPoolOptions};
use sqlx::{FromRow, QueryBuilder};

use crate::common::{Op, age_for, bulk_row, insert_email, insert_name, pk_for};

#[derive(Debug, FromRow)]
struct User {
    id: i64,
    email: String,
    #[allow(dead_code)]
    name: String,
    age: i32,
}

#[derive(Debug, FromRow)]
struct Post {
    id: i64,
    author_id: i64,
    #[allow(dead_code)]
    title: String,
    #[allow(dead_code)]
    body: String,
}

pub async fn connect(url: &str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(5)
        .min_connections(1)
        .connect(url)
        .await
        .expect("sqlx connect")
}

pub async fn run(pool: &PgPool, op: Op, seq: usize) -> i64 {
    match op {
        Op::InsertSingle => {
            let user = sqlx::query_as::<_, User>(
                "INSERT INTO users (email, name, age) VALUES ($1, $2, $3) \
                 RETURNING id, email, name, age",
            )
            .bind(insert_email(seq))
            .bind(insert_name(seq))
            .bind(age_for(seq))
            .fetch_one(pool)
            .await
            .expect("sqlx insert");
            user.id + i64::from(user.age)
        }
        Op::FindByPk => {
            let id = pk_for(seq);
            let user =
                sqlx::query_as::<_, User>("SELECT id, email, name, age FROM users WHERE id = $1")
                    .bind(id)
                    .fetch_one(pool)
                    .await
                    .expect("sqlx find");
            assert_eq!(user.id, id);
            user.id + i64::from(user.age) + user.email.len() as i64
        }
        Op::FilteredList => {
            let users = sqlx::query_as::<_, User>(
                "SELECT id, email, name, age FROM users \
                 WHERE age >= $1 ORDER BY id ASC LIMIT $2",
            )
            .bind(40i32)
            .bind(100i64)
            .fetch_all(pool)
            .await
            .expect("sqlx filtered list");
            assert_eq!(users.len(), 100);
            assert_eq!(users[0].id, 22);
            users.iter().map(|u| u.id).sum()
        }
        Op::UpdateByPk => {
            let id = pk_for(seq);
            let user = sqlx::query_as::<_, User>(
                "UPDATE users SET age = $1 WHERE id = $2 \
                 RETURNING id, email, name, age",
            )
            .bind(age_for(seq))
            .bind(id)
            .fetch_one(pool)
            .await
            .expect("sqlx update");
            assert_eq!(user.id, id);
            user.id + i64::from(user.age)
        }
        Op::BulkInsert1000 => {
            let rows: Vec<(String, String, i32)> = (0..1000).map(bulk_row).collect();
            let mut builder: QueryBuilder<sqlx::Postgres> =
                QueryBuilder::new("INSERT INTO users (email, name, age) ");
            builder.push_values(rows.iter(), |mut b, (email, name, age)| {
                b.push_bind(email).push_bind(name).push_bind(age);
            });
            builder.push(" RETURNING id, email, name, age");
            let inserted = builder
                .build_query_as::<User>()
                .fetch_all(pool)
                .await
                .expect("sqlx bulk");
            assert_eq!(inserted.len(), 1000);
            inserted.iter().map(|u| u.id).sum()
        }
        Op::EagerLoad => {
            // Two queries, batched by author id (same shape as the
            // ORMs' eager loaders), grouped in memory.
            let users = sqlx::query_as::<_, User>(
                "SELECT id, email, name, age FROM users ORDER BY id ASC LIMIT $1",
            )
            .bind(100i64)
            .fetch_all(pool)
            .await
            .expect("sqlx eager users");
            assert_eq!(users.len(), 100);
            let ids: Vec<i64> = users.iter().map(|u| u.id).collect();
            let posts = sqlx::query_as::<_, Post>(
                "SELECT id, author_id, title, body FROM posts \
                 WHERE author_id = ANY($1) ORDER BY id ASC",
            )
            .bind(&ids)
            .fetch_all(pool)
            .await
            .expect("sqlx eager posts");
            assert_eq!(posts.len(), 1000);
            let mut per_user = std::collections::HashMap::new();
            for post in &posts {
                *per_user.entry(post.author_id).or_insert(0usize) += 1;
            }
            assert!(users.iter().all(|u| per_user[&u.id] == 10));
            users.iter().map(|u| u.id).sum::<i64>() + posts.iter().map(|p| p.id).sum::<i64>()
        }
        Op::AggregateCount => {
            let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
                .fetch_one(pool)
                .await
                .expect("sqlx count");
            assert_eq!(count, 10_000);
            count
        }
    }
}

//! Diesel 2.4.1 + diesel-async 0.10.1 (bb8 pool) implementation.

use diesel::prelude::*;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::bb8::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl};

use crate::common::{Op, age_for, bulk_row, insert_email, insert_name, pk_for};

diesel::table! {
    users (id) {
        id -> Int8,
        email -> Text,
        name -> Text,
        age -> Int4,
    }
}

diesel::table! {
    posts (id) {
        id -> Int8,
        author_id -> Int8,
        title -> Text,
        body -> Text,
    }
}

diesel::joinable!(posts -> users (author_id));
diesel::allow_tables_to_appear_in_same_query!(users, posts);

#[derive(Debug, Queryable, Selectable, Identifiable)]
#[diesel(table_name = users)]
#[diesel(check_for_backend(diesel::pg::Pg))]
struct User {
    id: i64,
    email: String,
    #[allow(dead_code)]
    name: String,
    age: i32,
}

#[derive(Debug, Insertable)]
#[diesel(table_name = users)]
struct NewUser {
    email: String,
    name: String,
    age: i32,
}

#[derive(Debug, Queryable, Selectable, Identifiable, Associations)]
#[diesel(table_name = posts)]
#[diesel(belongs_to(User, foreign_key = author_id))]
#[diesel(check_for_backend(diesel::pg::Pg))]
struct Post {
    id: i64,
    author_id: i64,
    #[allow(dead_code)]
    title: String,
    #[allow(dead_code)]
    body: String,
}

pub type DieselPool = Pool<AsyncPgConnection>;

pub async fn connect(url: &str) -> DieselPool {
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(url);
    Pool::builder()
        .max_size(5)
        .min_idle(Some(1))
        .build(manager)
        .await
        .expect("diesel-async pool")
}

pub async fn run(pool: &DieselPool, op: Op, seq: usize) -> i64 {
    let mut conn = pool.get().await.expect("diesel pool checkout");
    match op {
        Op::InsertSingle => {
            let user: User = diesel::insert_into(users::table)
                .values(&NewUser {
                    email: insert_email(seq),
                    name: insert_name(seq),
                    age: age_for(seq),
                })
                .returning(User::as_returning())
                .get_result(&mut conn)
                .await
                .expect("diesel insert");
            user.id + i64::from(user.age)
        }
        Op::FindByPk => {
            let id = pk_for(seq);
            let user: User = users::table
                .find(id)
                .select(User::as_select())
                .first(&mut conn)
                .await
                .expect("diesel find");
            assert_eq!(user.id, id);
            user.id + i64::from(user.age) + user.email.len() as i64
        }
        Op::FilteredList => {
            let rows: Vec<User> = users::table
                .filter(users::age.ge(40))
                .order(users::id.asc())
                .limit(100)
                .select(User::as_select())
                .load(&mut conn)
                .await
                .expect("diesel filtered list");
            assert_eq!(rows.len(), 100);
            assert_eq!(rows[0].id, 22);
            rows.iter().map(|u| u.id).sum()
        }
        Op::UpdateByPk => {
            let id = pk_for(seq);
            let user: User = diesel::update(users::table.find(id))
                .set(users::age.eq(age_for(seq)))
                .returning(User::as_returning())
                .get_result(&mut conn)
                .await
                .expect("diesel update");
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
            let inserted: Vec<User> = diesel::insert_into(users::table)
                .values(&rows)
                .returning(User::as_returning())
                .get_results(&mut conn)
                .await
                .expect("diesel bulk");
            assert_eq!(inserted.len(), 1000);
            inserted.iter().map(|u| u.id).sum()
        }
        Op::EagerLoad => {
            let parents: Vec<User> = users::table
                .order(users::id.asc())
                .limit(100)
                .select(User::as_select())
                .load(&mut conn)
                .await
                .expect("diesel eager users");
            assert_eq!(parents.len(), 100);
            let children: Vec<Post> = Post::belonging_to(&parents)
                .order((posts::author_id.asc(), posts::id.asc()))
                .select(Post::as_select())
                .load(&mut conn)
                .await
                .expect("diesel eager posts");
            assert_eq!(children.len(), 1000);
            let grouped = children.grouped_by(&parents);
            assert_eq!(grouped.len(), 100);
            let mut sum = 0i64;
            for (user, user_posts) in parents.iter().zip(&grouped) {
                assert_eq!(user_posts.len(), 10);
                sum += user.id + user_posts.iter().map(|p| p.id).sum::<i64>();
            }
            sum
        }
        Op::AggregateCount => {
            let count: i64 = users::table
                .count()
                .get_result(&mut conn)
                .await
                .expect("diesel count");
            assert_eq!(count, 10_000);
            count
        }
    }
}

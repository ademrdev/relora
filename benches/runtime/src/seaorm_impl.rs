//! SeaORM 2.0.4 implementation.

use sea_orm::entity::prelude::*;
use sea_orm::{
    ConnectOptions, Database, DatabaseConnection, LoaderTrait, QueryOrder, QuerySelect, Set,
};

use crate::common::{Op, age_for, bulk_row, insert_email, insert_name, pk_for};

pub mod user {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "users")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub email: String,
        pub name: String,
        pub age: i32,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(has_many = "super::post::Entity")]
        Posts,
    }

    impl Related<super::post::Entity> for Entity {
        fn to() -> RelationDef {
            Relation::Posts.def()
        }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub mod post {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i64,
        pub author_id: i64,
        pub title: String,
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {
        #[sea_orm(
            belongs_to = "super::user::Entity",
            from = "Column::AuthorId",
            to = "super::user::Column::Id"
        )]
        Author,
    }

    impl Related<super::user::Entity> for Entity {
        fn to() -> RelationDef {
            Relation::Author.def()
        }
    }

    impl ActiveModelBehavior for ActiveModel {}
}

pub async fn connect(url: &str) -> DatabaseConnection {
    let mut options = ConnectOptions::new(url.to_owned());
    options
        .max_connections(5)
        .min_connections(1)
        .sqlx_logging(false);
    Database::connect(options).await.expect("sea-orm connect")
}

pub async fn run(db: &DatabaseConnection, op: Op, seq: usize) -> i64 {
    match op {
        Op::InsertSingle => {
            let user = user::ActiveModel {
                email: Set(insert_email(seq)),
                name: Set(insert_name(seq)),
                age: Set(age_for(seq)),
                ..Default::default()
            }
            .insert(db)
            .await
            .expect("sea-orm insert");
            user.id + i64::from(user.age)
        }
        Op::FindByPk => {
            let id = pk_for(seq);
            let user = user::Entity::find_by_id(id)
                .one(db)
                .await
                .expect("sea-orm find")
                .expect("seeded user exists");
            assert_eq!(user.id, id);
            user.id + i64::from(user.age) + user.email.len() as i64
        }
        Op::FilteredList => {
            let users = user::Entity::find()
                .filter(user::Column::Age.gte(40))
                .order_by_asc(user::Column::Id)
                .limit(100)
                .all(db)
                .await
                .expect("sea-orm filtered list");
            assert_eq!(users.len(), 100);
            assert_eq!(users[0].id, 22);
            users.iter().map(|u| u.id).sum()
        }
        Op::UpdateByPk => {
            let id = pk_for(seq);
            let user = user::ActiveModel {
                id: Set(id),
                age: Set(age_for(seq)),
                ..Default::default()
            }
            .update(db)
            .await
            .expect("sea-orm update");
            assert_eq!(user.id, id);
            user.id + i64::from(user.age)
        }
        Op::BulkInsert1000 => {
            let models: Vec<user::ActiveModel> = (0..1000)
                .map(|j| {
                    let (email, name, age) = bulk_row(j);
                    user::ActiveModel {
                        email: Set(email),
                        name: Set(name),
                        age: Set(age),
                        ..Default::default()
                    }
                })
                .collect();
            let inserted = user::Entity::insert_many(models)
                .exec_with_returning(db)
                .await
                .expect("sea-orm bulk");
            assert_eq!(inserted.len(), 1000);
            inserted.iter().map(|u| u.id).sum()
        }
        Op::EagerLoad => {
            // Batched loader (2 queries), not find_with_related's
            // JOIN, so LIMIT 100 bounds parent rows exactly like
            // the other libraries.
            let users = user::Entity::find()
                .order_by_asc(user::Column::Id)
                .limit(100)
                .all(db)
                .await
                .expect("sea-orm eager users");
            assert_eq!(users.len(), 100);
            let posts = users
                .load_many(post::Entity::find().order_by_asc(post::Column::Id), db)
                .await
                .expect("sea-orm eager posts");
            assert_eq!(posts.len(), 100);
            let mut sum = 0i64;
            for (user, user_posts) in users.iter().zip(&posts) {
                assert_eq!(user_posts.len(), 10);
                sum += user.id + user_posts.iter().map(|p| p.id).sum::<i64>();
            }
            sum
        }
        Op::AggregateCount => {
            let count = user::Entity::find().count(db).await.expect("sea-orm count");
            assert_eq!(count, 10_000);
            count as i64
        }
    }
}

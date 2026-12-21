//! # Joins
//!
//! `inner_join` / `left_join` join one more model through a
//! declared relation descriptor, or through an explicit typed
//! column equality (`inner_join_on` / `left_join_on` with
//! `Column::eq_column`) when no relation is declared. Inner
//! joins fetch `(M, N)` pairs; left joins fetch
//! `(M, Option<N>)`, keeping left rows with no match. Both
//! sides take typed filters (`filter_left` / `filter_right`),
//! ordering, and their own soft-delete scope. The right
//! scope and `match_filter_right` restrict which right rows
//! *match* (the `ON` clause), so on a left join a trashed or
//! match-filtered right row yields `None` instead of
//! eliminating the left row; `filter_right` is a `WHERE`
//! condition and eliminates unmatched left rows, as in SQL.
//! One join per query for now — chaining a second join, and
//! composing joins with `include`, are deferred.
//!
//! ```
//! use relora::Model;
//!
//! #[derive(Model)]
//! #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! pub struct User {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub email: String,
//! }
//!
//! #[derive(Model)]
//! pub struct Post {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     pub author_id: i64,
//!     pub title: String,
//! }
//!
//! // Relation-based left join SQL, placeholders only:
//! let sql = User::query()
//!     .filter(User::EMAIL.eq("ada@example.com".to_owned()))
//!     .left_join(User::POSTS)
//!     .match_filter_right(Post::TITLE.contains("rust"))
//!     .to_sql()
//!     .unwrap();
//! assert!(sql.contains("LEFT JOIN \"posts\" AS \"t1\""));
//! assert!(sql.contains("ON \"t0\".\"id\" = \"t1\".\"author_id\""));
//! assert!(!sql.contains("ada@example.com"));
//! assert!(!sql.contains("rust"));
//!
//! // The same join without a relation declaration:
//! let sql = User::query()
//!     .inner_join_on(User::ID.eq_column(Post::AUTHOR_ID))
//!     .to_sql()
//!     .unwrap();
//! assert!(sql.contains("INNER JOIN"));
//! ```
//!
//! An explicit equality needs matching field types, and a
//! relation joins only in its declared direction:
//!
//! ```compile_fail
//! use relora::Model;
//! # #[derive(Model)]
//! # #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! # pub struct User {
//! #     #[relora(primary_key, generated)]
//! #     pub id: i64,
//! #     pub email: String,
//! # }
//! # #[derive(Model)]
//! # pub struct Post {
//! #     #[relora(primary_key, generated)]
//! #     pub id: i64,
//! #     pub author_id: i64,
//! #     pub title: String,
//! # }
//! // i64 column against String column: no such equality.
//! let _ = User::ID.eq_column(Post::TITLE);
//! ```
//!
//! ```compile_fail
//! use relora::Model;
//! # #[derive(Model)]
//! # #[relora(has_many(name = "posts", target = Post, foreign_key = "author_id"))]
//! # pub struct User {
//! #     #[relora(primary_key, generated)]
//! #     pub id: i64,
//! # }
//! # #[derive(Model)]
//! # pub struct Post {
//! #     #[relora(primary_key, generated)]
//! #     pub id: i64,
//! #     pub author_id: i64,
//! # }
//! // User::POSTS joins from User, not from Post; declare the
//! // belongs_to on Post or use inner_join_on.
//! let _ = Post::query().inner_join(User::POSTS);
//! ```
//!

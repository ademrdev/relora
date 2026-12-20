//! Derive behavior through the `relora` facade: metadata, `NewX` /
//! `UpdateX` shapes, value mapping, typed columns, text enums, and
//! `find_by_<unique>` against a stub executor.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::future::Future;
use std::sync::Mutex;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use relora::core::{ArrayElementType, ColumnType, Condition, Executor, RawRow, Sql, Value};
use relora::{Model, TextEnum};
use uuid::Uuid;

/// Account status stored as text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, TextEnum)]
pub enum Status {
    /// Active account.
    Active,
    /// Temporarily on hold.
    #[relora(rename = "on-hold")]
    OnHold,
    /// Archived account.
    Archived,
}

/// Test model exercising every derive attribute.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "app_users")]
pub struct User {
    #[relora(primary_key, generated)]
    /// Field.
    pub id: i64,
    #[relora(unique, column = "email_address")]
    /// Field.
    pub email: String,
    /// Field.
    pub nickname: Option<String>,
    #[relora(default)]
    /// Field.
    pub age: i32,
    #[relora(default)]
    /// Field.
    pub bio: Option<String>,
    #[relora(text_enum)]
    /// Field.
    pub status: Status,
    #[relora(r#enum)]
    /// Field.
    pub previous_status: Option<Status>,
    #[relora(sensitive)]
    /// Field.
    pub password_hash: String,
    /// Field.
    pub tags: Vec<String>,
    /// Field.
    pub avatar: Option<Vec<u8>>,
    /// Field.
    pub meta: serde_json::Value,
    /// Field.
    pub external_id: Uuid,
    /// Field.
    pub birth_date: Option<NaiveDate>,
    /// Field.
    pub wake_time: Option<NaiveTime>,
    /// Field.
    pub score: f64,
    /// Field.
    pub active: bool,
    #[relora(created_at)]
    /// Field.
    pub created_at: DateTime<Utc>,
    #[relora(updated_at)]
    /// Field.
    pub updated_at: DateTime<Utc>,
    #[relora(soft_delete)]
    /// Field.
    pub deleted_at: Option<DateTime<Utc>>,
    #[relora(version)]
    /// Field.
    pub version: i64,
    #[relora(skip)]
    /// Field.
    pub cache: Vec<String>,
}

fn sample_user() -> User {
    User {
        id: 7,
        email: "ada@example.com".to_owned(),
        nickname: None,
        age: 36,
        bio: Some("hi".to_owned()),
        status: Status::OnHold,
        previous_status: Some(Status::Active),
        password_hash: "secret-hash".to_owned(),
        tags: vec!["a".to_owned()],
        avatar: Some(vec![1, 2, 3]),
        meta: serde_json::json!({"k": true}),
        external_id: Uuid::from_u128(9),
        birth_date: NaiveDate::from_ymd_opt(1990, 1, 2),
        wake_time: NaiveTime::from_hms_opt(6, 30, 0),
        score: 9.5,
        active: true,
        created_at: DateTime::from_timestamp(1_700_000_000, 0).unwrap(),
        updated_at: DateTime::from_timestamp(1_700_000_100, 0).unwrap(),
        deleted_at: None,
        version: 3,
        cache: vec!["cached".to_owned()],
    }
}

#[test]
fn metadata_is_complete() {
    let table = User::TABLE;
    assert_eq!(table.name, "app_users");
    // 21 fields minus the skipped one.
    assert_eq!(table.columns.len(), 20);
    let pk = table.primary_key().unwrap();
    assert_eq!(pk.name, "id");
    assert!(pk.generated());
    let email = table.column("email_address").unwrap();
    assert_eq!(email.field, "email");
    assert!(email.unique());
    assert!(table.column("password_hash").unwrap().sensitive());
    assert!(table.column("nickname").unwrap().nullable());
    assert!(table.column("age").unwrap().has_default());
    assert_eq!(table.created_at_column().unwrap().name, "created_at");
    assert_eq!(table.updated_at_column().unwrap().name, "updated_at");
    assert_eq!(table.soft_delete_column().unwrap().name, "deleted_at");
    assert_eq!(table.version_column().unwrap().name, "version");
    assert!(table.column("cache").is_none());
    // Declared column types are recorded for cursor validation.
    assert_eq!(table.column("id").unwrap().ty, ColumnType::I64);
    assert_eq!(table.column("email_address").unwrap().ty, ColumnType::Text);
    assert_eq!(
        table.column("tags").unwrap().ty,
        ColumnType::Array(ArrayElementType::Text)
    );
    assert_eq!(table.column("avatar").unwrap().ty, ColumnType::Bytes);
    assert_eq!(table.column("meta").unwrap().ty, ColumnType::Json);
    assert_eq!(table.column("status").unwrap().ty, ColumnType::Text);
}

#[test]
fn values_round_trip_through_from_values() {
    let user = sample_user();
    let values = user.values();
    assert_eq!(values.len(), 20);
    assert_eq!(values[0], Value::I64(7));
    assert_eq!(values[1], Value::Text("ada@example.com".to_owned()));
    assert_eq!(values[2], Value::Null);
    assert_eq!(values[5], Value::Text("on-hold".to_owned()));
    assert_eq!(
        values[8],
        Value::array(ArrayElementType::Text, vec![Value::Text("a".to_owned())]).unwrap()
    );
    assert_eq!(values[9], Value::Bytes(vec![1, 2, 3]));

    let loaded = User::from_values(values).unwrap();
    let mut expected = user.clone();
    expected.cache = Vec::new(); // skipped field loads as Default
    assert_eq!(loaded, expected);
    assert_eq!(user.pk_value(), Value::I64(7));

    // Wrong count and wrong type are decode errors, not panics.
    assert!(User::from_values(vec![Value::I64(1)]).is_err());
    let mut bad = user.values();
    bad[3] = Value::Text("not-a-number".to_owned());
    let err = User::from_values(bad).unwrap_err();
    assert!(err.to_string().contains("age"), "{err}");
}

#[test]
fn new_user_excludes_managed_and_defaults_are_optional() {
    let new = NewUser {
        email: "ada@example.com".to_owned(),
        nickname: None,
        age: None,       // omit -> database default
        bio: Some(None), // explicit NULL for nullable default field
        status: Status::Active,
        previous_status: None,
        password_hash: "hash".to_owned(),
        tags: vec![],
        avatar: None,
        meta: serde_json::json!({}),
        external_id: Uuid::from_u128(1),
        birth_date: None,
        wake_time: None,
        score: 1.0,
        active: true,
    };
    let values = User::new_values(&new);
    let names: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
    assert!(!names.contains(&"id"), "generated pk excluded: {names:?}");
    assert!(!names.contains(&"created_at"));
    assert!(!names.contains(&"deleted_at"));
    assert!(!names.contains(&"version"));
    assert!(!names.contains(&"age"), "None default omits column");
    assert!(names.contains(&"bio"), "Some(None) inserts NULL");
    let bio = values.iter().find(|(n, _)| *n == "bio").unwrap();
    assert_eq!(bio.1, Value::Null);
    let email = values.iter().find(|(n, _)| *n == "email_address").unwrap();
    assert_eq!(email.1, Value::Text("ada@example.com".to_owned()));

    // Sensitive fields are redacted in Debug.
    let debug = format!("{new:?}");
    assert!(!debug.contains("\"hash\""), "{debug}");
    assert!(debug.contains("<redacted>"), "{debug}");
}

#[test]
fn update_user_asymmetry() {
    let mut update = UpdateUser::default();
    assert_eq!(User::update_values(&update).len(), 0);

    update.age = Some(37); // non-nullable: Option<T>
    update.nickname = Some(None); // nullable: set NULL
    update.bio = Some(Some("new bio".to_owned()));
    let values = User::update_values(&update);
    assert_eq!(values.len(), 3);
    assert!(values.contains(&("age", Value::I32(37))));
    assert!(values.contains(&("nickname", Value::Null)));
    assert!(values.contains(&("bio", Value::Text("new bio".to_owned()))));
}

#[test]
fn client_primary_key_is_required_on_insert() {
    #[derive(Debug, Model)]
    struct ApiKey {
        /// Client-generated key.
        #[relora(primary_key)]
        id: Uuid,
        label: String,
    }
    let new = NewApiKey {
        id: Uuid::from_u128(5),
        label: "main".to_owned(),
    };
    let values = ApiKey::new_values(&new);
    assert_eq!(values[0].0, "id");
    assert_eq!(values[0].1, Value::Uuid(Uuid::from_u128(5)));
    assert_eq!(ApiKey::TABLE.name, "api_keys");
}

#[test]
fn typed_columns_build_conditions() {
    let condition = User::AGE.ge(18).and(User::EMAIL.like("%@example.com"));
    let mut params = Vec::new();
    let sql = Condition::write_all(&[condition], &mut params).unwrap();
    assert_eq!(
        sql,
        "(\"age\" >= $1 AND \"email_address\" LIKE $2 ESCAPE '\\')"
    );
    assert_eq!(User::STATUS.name(), "status");
    assert_eq!(
        User::STATUS.eq(Status::Active),
        Condition::Comparison {
            column: "status",
            op: relora::core::Op::Eq,
            value: Value::Text("active".to_owned()),
        }
    );
    assert_eq!(User::CREATED_AT.desc().column, "created_at");
}

#[test]
fn text_enum_round_trip_and_unknown() {
    assert_eq!(Status::OnHold.as_text(), "on-hold");
    assert_eq!(
        Status::from_text("archived", "status").unwrap(),
        Status::Archived
    );
    assert_eq!(Status::Active.to_string(), "active");
    assert_eq!("on-hold".parse::<Status>().unwrap(), Status::OnHold);
    let err = Status::from_text("bogus-value", "status").unwrap_err();
    assert!(!err.to_string().contains("bogus-value"), "{err}");
}

/// Stub executor capturing the generated SQL/params and returning
/// one canned user.
struct StubExecutor {
    captured: Mutex<Vec<(String, Vec<Value>)>>,
}

impl Executor for StubExecutor {
    fn fetch_models<'a, M: relora::core::Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<M>>> + Send + 'a {
        self.captured
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        let user = sample_user();
        std::future::ready(M::from_values(user.values()).map(|model| vec![model]))
    }

    fn execute<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<u64>> + Send + 'a {
        std::future::ready(Ok(0))
    }

    fn fetch_scalar_i64<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Option<i64>>> + Send + 'a {
        std::future::ready(Ok(None))
    }

    fn fetch_rows<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<RawRow>>> + Send + 'a {
        std::future::ready(Ok(Vec::new()))
    }
}

#[tokio::test]
async fn find_by_unique_generates_parameterized_sql() {
    let executor = StubExecutor {
        captured: Mutex::new(Vec::new()),
    };
    let found = User::find_by_email(&executor, "ada@example.com")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(found.id, 7);
    let captured = executor.captured.lock().unwrap();
    assert_eq!(captured.len(), 1);
    let (sql, params) = &captured[0];
    assert!(
        sql.starts_with("SELECT \"id\", \"email_address\","),
        "{sql}"
    );
    assert!(
        sql.contains("FROM \"app_users\" WHERE \"email_address\" = $1"),
        "{sql}"
    );
    assert!(sql.contains("LIMIT $2"), "{sql}");
    assert_eq!(
        params,
        &vec![Value::Text("ada@example.com".to_owned()), Value::I64(2)]
    );
}

/// Nullable unique column + raw-identifier field.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "accounts")]
pub struct Account {
    /// Primary key.
    #[relora(primary_key, generated)]
    pub id: i64,
    /// Nullable unique email.
    #[relora(unique)]
    pub email: Option<String>,
    /// Raw-identifier unique field.
    #[relora(unique)]
    pub r#type: String,
    /// Soft-delete timestamp.
    #[relora(soft_delete)]
    pub deleted_at: Option<DateTime<Utc>>,
}

/// Capturing stub returning no rows.
struct EmptyStub {
    captured: Mutex<Vec<(String, Vec<Value>)>>,
}

impl Executor for EmptyStub {
    fn fetch_models<'a, M: relora::core::Model + 'a>(
        &'a self,
        sql: Sql<'a>,
        params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<M>>> + Send + 'a {
        self.captured
            .lock()
            .unwrap()
            .push((sql.as_str().to_owned(), params));
        std::future::ready(Ok(Vec::new()))
    }

    fn execute<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<u64>> + Send + 'a {
        std::future::ready(Ok(0))
    }

    fn fetch_scalar_i64<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Option<i64>>> + Send + 'a {
        std::future::ready(Ok(None))
    }

    fn fetch_rows<'a>(
        &'a self,
        _sql: Sql<'a>,
        _params: Vec<Value>,
    ) -> impl Future<Output = relora::Result<Vec<RawRow>>> + Send + 'a {
        std::future::ready(Ok(Vec::new()))
    }
}

#[tokio::test]
async fn find_by_nullable_unique_matches_null() {
    let stub = EmptyStub {
        captured: Mutex::new(Vec::new()),
    };
    // None matches NULL via IS NULL (no bound parameter for it),
    // soft-deleted rows still excluded.
    assert!(Account::find_by_email(&stub, None).await.unwrap().is_none());
    let (sql, params) = stub.captured.lock().unwrap()[0].clone();
    assert!(
        sql.contains("WHERE \"email\" IS NULL AND \"deleted_at\" IS NULL"),
        "{sql}"
    );
    assert_eq!(params, vec![Value::I64(2)]);

    // Some(..) binds the inner value.
    assert!(
        Account::find_by_email(&stub, Some("ada@example.com"))
            .await
            .unwrap()
            .is_none()
    );
    let (sql, params) = stub.captured.lock().unwrap()[1].clone();
    assert!(sql.contains("WHERE \"email\" = $1"), "{sql}");
    assert_eq!(
        params,
        vec![Value::Text("ada@example.com".to_owned()), Value::I64(2)]
    );

    // Raw-identifier field: finder and column strip the r# prefix.
    assert!(
        Account::find_by_type(&stub, "admin")
            .await
            .unwrap()
            .is_none()
    );
    let (sql, _) = stub.captured.lock().unwrap()[2].clone();
    assert!(sql.contains("WHERE \"type\" = $1"), "{sql}");
    assert_eq!(Account::TYPE.name(), "type");
}

/// Sensitive primary key + sensitive column + BYTEA[] field.
#[derive(Debug, Clone, PartialEq, Model)]
#[relora(table = "vaults")]
pub struct Vault {
    #[relora(primary_key, sensitive)]
    /// Field.
    pub token: String,
    #[relora(sensitive)]
    /// Field.
    pub secret: String,
    /// Field.
    pub chunks: Vec<Option<u8>>,
    /// Field.
    pub blob: Vec<u8>,
}

#[test]
fn bytea_and_bytea_array_metadata_and_values() {
    // Vec<u8> is a single BYTEA; Vec<Option<u8>> is BYTEA[].
    assert_eq!(Vault::TABLE.column("blob").unwrap().ty, ColumnType::Bytes);
    assert_eq!(
        Vault::TABLE.column("chunks").unwrap().ty,
        ColumnType::Array(ArrayElementType::Bytes)
    );
    let vault = Vault {
        token: "tok".to_owned(),
        secret: "shh".to_owned(),
        chunks: vec![Some(1), None, Some(255)],
        blob: vec![9, 8],
    };
    let values = vault.values();
    assert_eq!(
        values[2],
        Value::Array {
            element: ArrayElementType::Bytes,
            items: vec![Value::Bytes(vec![1]), Value::Null, Value::Bytes(vec![255])],
        }
    );
    assert_eq!(values[3], Value::Bytes(vec![9, 8]));
    assert_eq!(Vault::from_values(values).unwrap(), vault);
}

#[tokio::test]
async fn sensitive_columns_rejected_in_cursor_and_redacted_in_conflict() {
    let stub = EmptyStub {
        captured: Mutex::new(Vec::new()),
    };
    // Ordering by a sensitive column is rejected before any fetch.
    let err = Vault::query()
        .order_by(Vault::SECRET.asc())
        .cursor_page(&stub, 2, None)
        .await
        .unwrap_err();
    assert!(
        matches!(err, relora::core::Error::InvalidQuery { .. }),
        "{err:?}"
    );
    assert!(err.to_string().contains("sensitive"), "{err}");
    // Even the default ordering is rejected: the sensitive
    // primary key would be appended as tie-breaker and land in
    // the cursor.
    let err = Vault::query()
        .cursor_page(&stub, 2, None)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("sensitive"), "{err}");
    assert_eq!(stub.captured.lock().unwrap().len(), 0, "no fetch ran");

    // Conflict for a sensitive primary key never renders it.
    let err = Vault::update(
        &stub,
        "super-secret-token".to_owned(),
        UpdateVault {
            secret: Some("new".to_owned()),
            ..UpdateVault::default()
        },
    )
    .await
    .unwrap_err();
    assert!(
        matches!(err, relora::core::Error::Conflict { ref id, .. } if id == "<redacted>"),
        "{err:?}"
    );
    assert!(!err.to_string().contains("super-secret-token"), "{err}");
    assert!(
        !format!("{err:?}").contains("super-secret-token"),
        "{err:?}"
    );
}

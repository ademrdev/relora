//! # Schema-drift checking (`relora check`)
//!
//! Types are checked against structs at compile time, not
//! against the live database. Build a schema manifest from
//! model metadata, write it as JSON, and let the CLI compare
//! it with the database (exit `0` ok, `1` drift, `2` check
//! failed); or call `check_schema` directly:
//!
//! ```
//! use relora::{Model, SchemaManifest};
//!
//! #[derive(Model)]
//! #[relora(table = "users")]
//! pub struct User {
//!     #[relora(primary_key, generated)]
//!     pub id: i64,
//!     #[relora(unique)]
//!     pub email: String,
//! }
//!
//! let manifest = SchemaManifest::builder().model::<User>().build().unwrap();
//! let json = manifest.to_json();
//! assert!(json.contains("\"users\""));
//! // Write `json` to schema-manifest.json, then:
//! //   relora check --manifest schema-manifest.json
//! ```
//!

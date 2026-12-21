//! Manifest JSON: hand-rolled over `serde_json` (already a
//! core dependency for JSONB values), so no derive dependency
//! is added for one file format.
//!
//! Format (version 1):
//!
//! ```json
//! {
//!   "version": 1,
//!   "tables": [
//!     {"name": "users", "columns": [
//!       {"name": "id", "type": "i64", "nullable": false,
//!        "primary_key": true, "unique": false,
//!        "generated": true, "has_default": false}
//!     ]}
//!   ]
//! }
//! ```
//!
//! Parsing is strict: duplicate keys (which `serde_json`
//! would silently collapse, last-wins), unknown keys, wrong
//! types, unknown type labels, names with control
//! characters, and structurally invalid manifests (see
//! [`SchemaManifest::validate`]) are errors, so a typo in a
//! hand-edited manifest fails loudly instead of silently
//! checking less. Boolean column flags may be omitted
//! (default `false`); `name` and `type` are required.

use serde_json::{Map, Value as Json, json};

use super::{
    MANIFEST_VERSION, MAX_MANIFEST_BYTES, ManifestColumn, ManifestTable, SchemaManifest,
    column_type_label, parse_column_type, validate_manifest_name,
};
use crate::error::{Error, Result};
use crate::meta::ColumnFlags;

impl SchemaManifest {
    /// Serializes the manifest as pretty JSON (the file
    /// `relora check --manifest` reads).
    #[must_use]
    pub fn to_json(&self) -> String {
        let tables: Vec<Json> = self
            .tables
            .iter()
            .map(|table| {
                let columns: Vec<Json> = table
                    .columns
                    .iter()
                    .map(|column| {
                        json!({
                            "name": column.name,
                            "type": column_type_label(column.ty),
                            "nullable": column.nullable(),
                            "primary_key": column.primary_key(),
                            "unique": column.unique(),
                            "generated": column.generated(),
                            "has_default": column.has_default(),
                        })
                    })
                    .collect();
                json!({"name": table.name, "columns": columns})
            })
            .collect();
        let manifest = json!({"version": self.version, "tables": tables});
        // Serializing plain strings/numbers/bools cannot fail;
        // fall back rather than panicking.
        serde_json::to_string_pretty(&manifest)
            .unwrap_or_else(|_| "{\"version\":1,\"tables\":[]}".to_owned())
    }

    /// Parses and validates a manifest from JSON.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidConfig`] for input over
    /// [`MAX_MANIFEST_BYTES`], malformed JSON, unknown
    /// keys/type labels, or a structurally invalid manifest.
    /// Messages name the offending key/table/column, never
    /// echo the whole document.
    pub fn from_json(text: &str) -> Result<Self> {
        if text.len() > MAX_MANIFEST_BYTES {
            return Err(Error::invalid_config(format!(
                "schema manifest is {} bytes, over the {MAX_MANIFEST_BYTES}-byte limit",
                text.len()
            )));
        }
        let value: Json = serde_json::from_str(text).map_err(|error| {
            Error::invalid_config(format!("schema manifest is not valid JSON: {error}"))
        })?;
        // serde_json collapses duplicate object keys
        // (last wins); a hand-edited manifest with a
        // duplicated "name"/"type"/flag key must fail
        // loudly instead of silently checking the last
        // value (audit LOW). The text is known-valid JSON
        // at this point, so the scanner can assume syntax.
        reject_duplicate_keys(text)?;
        let root = as_object(&value, "manifest")?;
        reject_unknown_keys(root, &["version", "tables"], "manifest")?;
        let version = root
            .get("version")
            .and_then(Json::as_u64)
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| {
                Error::invalid_config("schema manifest \"version\" must be an integer")
            })?;
        if version != MANIFEST_VERSION {
            return Err(Error::invalid_config(format!(
                "unsupported schema manifest version {version} \
                 (expected {MANIFEST_VERSION})"
            )));
        }
        let tables_json = root
            .get("tables")
            .and_then(Json::as_array)
            .ok_or_else(|| Error::invalid_config("schema manifest \"tables\" must be an array"))?;
        let mut tables = Vec::with_capacity(tables_json.len());
        for table_json in tables_json {
            tables.push(parse_table(table_json)?);
        }
        let manifest = Self { version, tables };
        manifest.validate()?;
        Ok(manifest)
    }
}

fn parse_table(value: &Json) -> Result<ManifestTable> {
    let object = as_object(value, "manifest table")?;
    reject_unknown_keys(object, &["name", "columns"], "manifest table")?;
    let name = required_string(object, "name", "manifest table")?;
    validate_manifest_name(&name, "table")?;
    let columns_json = object
        .get("columns")
        .and_then(Json::as_array)
        .ok_or_else(|| {
            Error::invalid_config(format!(
                "schema manifest table {name} \"columns\" must be an array"
            ))
        })?;
    let mut columns = Vec::with_capacity(columns_json.len());
    for column_json in columns_json {
        columns.push(parse_column(column_json, &name)?);
    }
    Ok(ManifestTable { name, columns })
}

fn parse_column(value: &Json, table: &str) -> Result<ManifestColumn> {
    let object = as_object(value, "manifest column")?;
    reject_unknown_keys(
        object,
        &[
            "name",
            "type",
            "nullable",
            "primary_key",
            "unique",
            "generated",
            "has_default",
        ],
        "manifest column",
    )?;
    let name = required_string(object, "name", "manifest column")?;
    validate_manifest_name(&name, "column")?;
    let type_label = required_string(object, "type", "manifest column")?;
    // The label is not echoed: it is arbitrary file
    // content and could carry control characters.
    let ty = parse_column_type(&type_label).ok_or_else(|| {
        Error::invalid_config(format!(
            "schema manifest column {table}.{name} has an unknown type"
        ))
    })?;
    let mut flags = ColumnFlags::NONE;
    for (key, flag) in [
        ("nullable", ColumnFlags::NULLABLE),
        ("primary_key", ColumnFlags::PRIMARY_KEY),
        ("unique", ColumnFlags::UNIQUE),
        ("generated", ColumnFlags::GENERATED),
        ("has_default", ColumnFlags::HAS_DEFAULT),
    ] {
        if optional_bool(object, key, table)? {
            flags = flags.union(flag);
        }
    }
    Ok(ManifestColumn::new(name, ty).with_flags(flags))
}

fn as_object<'a>(value: &'a Json, what: &str) -> Result<&'a Map<String, Json>> {
    value
        .as_object()
        .ok_or_else(|| Error::invalid_config(format!("schema {what} must be a JSON object")))
}

fn reject_unknown_keys(object: &Map<String, Json>, allowed: &[&str], what: &str) -> Result<()> {
    for key in object.keys() {
        if !allowed.contains(&key.as_str()) {
            // The key is not echoed: it is arbitrary file
            // content and could carry control characters.
            return Err(Error::invalid_config(format!(
                "schema {what} has an unknown key"
            )));
        }
    }
    Ok(())
}

fn required_string(object: &Map<String, Json>, key: &str, what: &str) -> Result<String> {
    object
        .get(key)
        .and_then(Json::as_str)
        .map(str::to_owned)
        .ok_or_else(|| Error::invalid_config(format!("schema {what} \"{key}\" must be a string")))
}

fn optional_bool(object: &Map<String, Json>, key: &str, table: &str) -> Result<bool> {
    match object.get(key) {
        None => Ok(false),
        Some(Json::Bool(value)) => Ok(*value),
        Some(_) => Err(Error::invalid_config(format!(
            "schema manifest column in table {table}: \"{key}\" must be a boolean"
        ))),
    }
}

/// Rejects duplicate keys in any JSON object in `text`
/// (audit LOW). Runs after `serde_json` has validated the
/// syntax, so malformed input here is reported as invalid
/// JSON rather than distinguished. Keys are compared after
/// escape decoding, so `"name"` and `"\u006eame"` collide.
/// The offending key is not echoed (arbitrary file
/// content).
fn reject_duplicate_keys(text: &str) -> Result<()> {
    let mut scanner = KeyScanner { text, pos: 0 };
    scanner.scan_value()
}

/// Minimal JSON walker tracking object keys only; values
/// are skipped structurally.
struct KeyScanner<'a> {
    text: &'a str,
    pos: usize,
}

impl KeyScanner<'_> {
    fn scan_value(&mut self) -> Result<()> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.scan_object(),
            Some(b'[') => self.scan_array(),
            Some(b'"') => self.scan_string().map(|_| ()),
            Some(_) => self.scan_literal(),
            None => Err(Self::invalid()),
        }
    }

    fn scan_object(&mut self) -> Result<()> {
        self.pos += 1; // '{'
        let mut keys = std::collections::HashSet::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.skip_ws();
            let key = self.scan_string()?;
            if !keys.insert(key) {
                return Err(Error::invalid_config(
                    "schema manifest contains a duplicate JSON object key",
                ));
            }
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(Self::invalid());
            }
            self.pos += 1;
            self.scan_value()?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(Self::invalid()),
            }
        }
    }

    fn scan_array(&mut self) -> Result<()> {
        self.pos += 1; // '['
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(());
        }
        loop {
            self.scan_value()?;
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(());
                }
                _ => return Err(Self::invalid()),
            }
        }
    }

    /// Scans a JSON string, returning it escape-decoded
    /// (for key comparison).
    fn scan_string(&mut self) -> Result<String> {
        if self.peek() != Some(b'"') {
            return Err(Self::invalid());
        }
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(ch) = self.next_char() else {
                return Err(Self::invalid());
            };
            match ch {
                '"' => return Ok(out),
                '\\' => out.push(self.scan_escape()?),
                ch => out.push(ch),
            }
        }
    }

    fn scan_escape(&mut self) -> Result<char> {
        let Some(ch) = self.next_char() else {
            return Err(Self::invalid());
        };
        Ok(match ch {
            '"' => '"',
            '\\' => '\\',
            '/' => '/',
            'b' => '\u{8}',
            'f' => '\u{c}',
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            'u' => return self.scan_unicode_escape(),
            _ => return Err(Self::invalid()),
        })
    }

    fn scan_unicode_escape(&mut self) -> Result<char> {
        let unit = self.scan_hex4()?;
        if (0xD800..0xDC00).contains(&unit) {
            // High surrogate: a "\uXXXX" low surrogate must
            // follow (serde_json already validated this).
            if self.next_char() != Some('\\') || self.next_char() != Some('u') {
                return Err(Self::invalid());
            }
            let low = self.scan_hex4()?;
            if !(0xDC00..0xE000).contains(&low) {
                return Err(Self::invalid());
            }
            let code = 0x1_0000 + ((unit - 0xD800) << 10) + (low - 0xDC00);
            char::from_u32(code).ok_or_else(Self::invalid)
        } else {
            char::from_u32(unit).ok_or_else(Self::invalid)
        }
    }

    fn scan_hex4(&mut self) -> Result<u32> {
        let mut value: u32 = 0;
        for _ in 0..4 {
            let digit = self
                .next_char()
                .and_then(|ch| ch.to_digit(16))
                .ok_or_else(Self::invalid)?;
            value = value * 16 + digit;
        }
        Ok(value)
    }

    /// Skips a number / `true` / `false` / `null` literal.
    fn scan_literal(&mut self) -> Result<()> {
        let start = self.pos;
        while matches!(self.peek(), Some(byte) if !matches!(byte, b',' | b'}' | b']')
            && !byte.is_ascii_whitespace())
        {
            self.pos += 1;
        }
        if self.pos == start {
            return Err(Self::invalid());
        }
        Ok(())
    }

    fn skip_ws(&mut self) {
        while matches!(self.peek(), Some(byte) if byte.is_ascii_whitespace()) {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    fn next_char(&mut self) -> Option<char> {
        let ch = self.text[self.pos..].chars().next()?;
        self.pos += ch.len_utf8();
        Some(ch)
    }

    fn invalid() -> Error {
        Error::invalid_config("schema manifest is not valid JSON")
    }
}

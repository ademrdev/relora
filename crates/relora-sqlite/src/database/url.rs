//! Exact parsing of SQLite URL parameters (`mode=`,
//! `cache=`, `immutable=`; `vfs=` is rejected), so
//! connection options respect what the URL declares
//! instead of overriding it.

use relora_core::{Error, Result};

use super::DatabaseOptions;

/// Accepts a bare file path by adding the `sqlite:` prefix
/// sqlx expects. A `sqlite:` scheme in any letter case is
/// normalized to lowercase (URL schemes are case-insensitive);
/// anything else is treated as a bare path.
pub(super) fn normalize_url(url: &str) -> String {
    match url.get(..7) {
        Some(prefix) if prefix.eq_ignore_ascii_case("sqlite:") => {
            format!("sqlite:{}", &url[7..])
        }
        _ => format!("sqlite:{url}"),
    }
}

/// What a normalized SQLite URL itself declares, parsed
/// exactly (filename and query parameters), never by
/// substring: a file literally named `mode=memory.db` or
/// `x:memory:.db` is a file, not an in-memory database.
///
/// The filename and the parameter keys/values are
/// percent-decoded before comparison, matching sqlx (which
/// percent-decodes the filename and form-decodes the
/// parameters): `sqlite:%3Amemory%3A`,
/// `sqlite:file::memory:`, and `cache=%70rivate` are the
/// in-memory / private-cache forms they decode to, not
/// loopholes around the checks that use these facts
/// (audit2 H2). A decoded `file:` filename containing `?`
/// is rejected outright: sqlx hands the decoded filename
/// to SQLite with the URI flag, so an encoded
/// `%3Fmode%3Drwc` / `%3Fcache%3Dprivate` would embed URI
/// parameters SQLite honors over the outer parameters,
/// options, and the CLI's forced read-only mode
/// (audit3 HIGH). Parameters belong after a literal `?`,
/// where this parser sees them.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct UrlFacts {
    /// `mode=` parameter, when present.
    pub(super) mode: Option<UrlMode>,
    /// `cache=private` was given.
    pub(super) cache_private: bool,
    /// `immutable=true/1` was given.
    pub(super) immutable: bool,
    /// The filename itself spells an in-memory database
    /// (`:memory:` / `file::memory:`, percent-encoded or
    /// not), as opposed to `mode=memory` naming one.
    pub(super) filename_memory: bool,
}

/// The `mode=` query parameter values sqlx understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UrlMode {
    /// `mode=ro`: read-only, must exist.
    ReadOnly,
    /// `mode=rw`: read-write, must exist.
    ReadWrite,
    /// `mode=rwc`: read-write, create if missing.
    ReadWriteCreate,
    /// `mode=memory`: in-memory.
    Memory,
}

/// Percent-decodes `%XX` sequences to raw bytes (an invalid
/// or truncated sequence stays literal, as in sqlx's
/// decoder). With `form`, `+` also decodes to a space —
/// query parameters are form-encoded, filenames are not.
fn percent_decode(text: &str, form: bool) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |byte: u8| match byte {
            b'0'..=b'9' => Some(byte - b'0'),
            b'a'..=b'f' => Some(byte - b'a' + 10),
            b'A'..=b'F' => Some(byte - b'A' + 10),
            _ => None,
        };
        if bytes[i] == b'%'
            && let (Some(high), Some(low)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push(high * 16 + low);
            i += 3;
        } else if form && bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// Form-decodes one query key/value the way sqlx does.
fn decode_param(text: &str) -> String {
    String::from_utf8_lossy(&percent_decode(text, true)).into_owned()
}

impl UrlFacts {
    /// The database is in-memory (`:memory:` filename in
    /// any spelling, or `mode=memory`).
    pub(super) fn in_memory(&self) -> bool {
        self.filename_memory || self.mode == Some(UrlMode::Memory)
    }

    /// Parses the query parameters into `self`, rejecting
    /// duplicates and unknown values (see [`Self::parse`]).
    fn parse_params(&mut self, params: &str) -> Result<()> {
        let mut seen_mode = false;
        let mut seen_cache = false;
        let mut seen_immutable = false;
        for pair in params.split('&').filter(|pair| !pair.is_empty()) {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let (key, value) = (decode_param(key), decode_param(value));
            match key.as_str() {
                "mode" => {
                    if seen_mode {
                        return Err(Error::invalid_config(
                            "duplicate mode parameter in SQLite connection string",
                        ));
                    }
                    seen_mode = true;
                    self.mode = Some(match value.as_str() {
                        "ro" => UrlMode::ReadOnly,
                        "rw" => UrlMode::ReadWrite,
                        "rwc" => UrlMode::ReadWriteCreate,
                        "memory" => UrlMode::Memory,
                        _ => {
                            return Err(Error::invalid_config(
                                "unknown mode parameter in SQLite connection string",
                            ));
                        }
                    });
                }
                "cache" => {
                    if seen_cache {
                        return Err(Error::invalid_config(
                            "duplicate cache parameter in SQLite connection string",
                        ));
                    }
                    seen_cache = true;
                    self.cache_private = match value.as_str() {
                        "private" => true,
                        "shared" => false,
                        _ => {
                            return Err(Error::invalid_config(
                                "unknown cache parameter in SQLite connection string",
                            ));
                        }
                    };
                }
                "immutable" => {
                    if seen_immutable {
                        return Err(Error::invalid_config(
                            "duplicate immutable parameter in SQLite connection string",
                        ));
                    }
                    seen_immutable = true;
                    self.immutable = match value.as_str() {
                        "true" | "1" => true,
                        "false" | "0" => false,
                        _ => {
                            return Err(Error::invalid_config(
                                "unknown immutable parameter in SQLite connection string",
                            ));
                        }
                    };
                }
                // Audit4 medium: sqlx honors `vfs=` by
                // handing it to SQLite as the VFS name —
                // `vfs=unix-none` disables file locking
                // entirely, undercutting the migrator's
                // `BEGIN IMMEDIATE` serialization and any
                // read-only/locking guarantee the caller
                // thinks the URL declares. Relora never
                // selects a VFS, so reject it (the key is
                // form-decoded above, so `%76fs=` is the
                // same parameter sqlx would see) instead of
                // silently passing it through.
                "vfs" => {
                    return Err(Error::invalid_config(
                        "vfs parameter in SQLite connection string is not supported",
                    ));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Parses the filename and query parameters of a
    /// normalized (`sqlite:`-prefixed) URL.
    ///
    /// # Errors
    ///
    /// [`Error::InvalidConfig`] for a decoded `file:`
    /// filename containing `?` (embedded URI parameters —
    /// see the type docs), an empty filename
    /// (outside `mode=memory`; an empty filename is a
    /// private temporary database per connection, which a
    /// pool cannot share), a duplicated
    /// `mode`/`cache`/`immutable` parameter (ambiguous —
    /// sqlx would apply them in order and the result depends
    /// on that order), an unknown `mode`/`cache`/`immutable`
    /// value, a `vfs` parameter (audit4 medium: a custom
    /// VFS such as `unix-none` disables locking), or
    /// contradictory parameters (`immutable=true`
    /// with `mode=rw`/`rwc`/`memory` or a `:memory:`
    /// filename; a non-`memory` mode with a `:memory:`
    /// filename). Unknown parameters are left for sqlx to
    /// reject.
    pub(super) fn parse(normalized: &str) -> Result<Self> {
        let rest = normalized.strip_prefix("sqlite:").unwrap_or(normalized);
        let rest = rest.strip_prefix("//").unwrap_or(rest);
        let (filename, params) = match rest.split_once('?') {
            Some((filename, params)) => (filename, Some(params)),
            None => (rest, None),
        };
        // sqlx percent-decodes the filename, then hands it
        // to SQLite with the URI flag: a decoded `:memory:`
        // or `file::memory:` (the `file:` scheme is
        // case-insensitive) is an in-memory database however
        // it was spelled, and a decoded empty name (or bare
        // `file:`) is a per-connection temporary database.
        let decoded = percent_decode(filename, false);
        let file_rest = decoded
            .get(..5)
            .filter(|prefix| prefix.eq_ignore_ascii_case(b"file:"))
            .map(|_| &decoded[5..]);
        // Audit3 HIGH: a `?` that only appears after
        // percent-decoding a `file:` filename embeds URI
        // parameters (`file:app.db%3Fmode%3Drwc`,
        // `file::memory:%3Fcache%3Dprivate`,
        // `file:app.db%3Fnolock%3D1`, any parameter at all)
        // that SQLite — handed the decoded filename with
        // the URI flag — honors over the outer query
        // parameters, `DatabaseOptions`, and a forced
        // read-only mode. Reject every embedded form, not
        // just known parameter names. A decoded `?` in a
        // non-`file:` filename stays a literal filename
        // character (`sqlite:app%3Fmode%3Dro.db`), as does a
        // double-encoded `%253F` (SQLite percent-decodes
        // the URI path once, after splitting parameters).
        if file_rest.is_some_and(|rest| rest.contains(&b'?')) {
            return Err(Error::invalid_config(
                "SQLite connection string embeds URI parameters in a file: filename (percent-encoded ?); put parameters after a literal ? instead",
            ));
        }
        let filename_memory = decoded == b":memory:" || file_rest == Some(b":memory:".as_slice());
        let empty_filename = decoded.is_empty() || file_rest == Some(b"".as_slice());
        let mut facts = Self {
            filename_memory,
            ..Self::default()
        };
        if let Some(params) = params {
            facts.parse_params(params)?;
        }
        if empty_filename && !facts.in_memory() {
            return Err(Error::invalid_config(
                "SQLite connection string has no database filename",
            ));
        }
        // Contradictions inside the URL itself are config
        // errors, never a silent winner (audit2 low):
        // `immutable` implies read-only file access, and a
        // `:memory:` filename is already in-memory.
        if facts.immutable
            && (facts.filename_memory
                || matches!(
                    facts.mode,
                    Some(UrlMode::ReadWrite | UrlMode::ReadWriteCreate | UrlMode::Memory)
                ))
        {
            return Err(Error::invalid_config(
                "immutable=true in SQLite connection string conflicts with its mode/filename; immutable is read-only file access",
            ));
        }
        if facts.filename_memory && facts.mode.is_some_and(|mode| mode != UrlMode::Memory) {
            return Err(Error::invalid_config(
                "SQLite connection string combines a :memory: filename with a non-memory mode; set the access mode in one place only",
            ));
        }
        Ok(facts)
    }

    /// Resolves effective `(read_only, create_if_missing)`
    /// from the URL's `mode`/`immutable` and the caller's
    /// options. The URL wins where it speaks; a direct
    /// contradiction with an explicitly-set option is
    /// [`Error::InvalidConfig`], never a silent override.
    ///
    /// `DatabaseOptions` defaults (`read_only = false`,
    /// `create_if_missing = true`) are the *absence* of an
    /// opinion, so `mode=ro` with default options simply
    /// opens read-only, and `read_only = true` agreeing with
    /// `mode=ro` is fine. The non-default values
    /// (`read_only = true`, `create_if_missing = false`) are
    /// explicit opinions: where one contradicts the URL's
    /// mode (`mode=rwc` with either, `mode=rw`/`memory` with
    /// `read_only = true`), that is an error instead of
    /// silently picking a winner.
    pub(super) fn resolve_access(&self, options: &DatabaseOptions) -> Result<(bool, bool)> {
        let conflict = |what: &str| {
            Error::invalid_config(format!(
                "SQLite connection string {what} conflicts with DatabaseOptions; set the access mode in one place only"
            ))
        };
        match self.mode {
            Some(UrlMode::ReadOnly) => Ok((true, false)),
            Some(UrlMode::ReadWrite) => {
                if options.read_only {
                    return Err(conflict("mode=rw"));
                }
                Ok((false, false))
            }
            Some(UrlMode::ReadWriteCreate) => {
                if options.read_only || !options.create_if_missing {
                    return Err(conflict("mode=rwc"));
                }
                Ok((false, true))
            }
            Some(UrlMode::Memory) => {
                if options.read_only {
                    return Err(conflict("mode=memory"));
                }
                Ok((false, false))
            }
            None if self.immutable => {
                // immutable implies read-only access in SQLite.
                Ok((true, false))
            }
            None if self.in_memory() => {
                if options.read_only {
                    return Err(conflict(":memory:"));
                }
                Ok((false, false))
            }
            None => Ok((
                options.read_only,
                options.create_if_missing && !options.read_only,
            )),
        }
    }
}

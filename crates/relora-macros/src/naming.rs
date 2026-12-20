//! Name conversions for the derive macros: `snake_case`,
//! `SCREAMING_SNAKE_CASE`, and naive English pluralization for
//! default table names.

/// Converts a `CamelCase` identifier to `snake_case`, treating a
/// run of capitals as one word (`HTTPServer` -> `http_server`).
pub(crate) fn snake_case(name: &str) -> String {
    let chars: Vec<char> = name.chars().collect();
    let mut out = String::with_capacity(name.len() + 4);
    for (i, ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() {
            let prev_is_lower_or_digit =
                i > 0 && (chars[i - 1].is_ascii_lowercase() || chars[i - 1].is_ascii_digit());
            let next_is_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if i > 0 && (prev_is_lower_or_digit || next_is_lower) {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(*ch);
        }
    }
    out
}

/// Converts a field name to its column-constant name:
/// `created_at` -> `CREATED_AT`.
pub(crate) fn screaming_snake_case(field: &str) -> String {
    strip_raw(field)
        .chars()
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Naive pluralization for default table names: `user` -> `users`,
/// `category` -> `categories`, `status` -> `statuses`. Irregular
/// nouns (`person`) need an explicit `#[relora(table = "...")]`.
pub(crate) fn pluralize(snake: &str) -> String {
    if let Some(stem) = snake.strip_suffix('y') {
        let prev_is_consonant = stem
            .chars()
            .last()
            .is_some_and(|c| c.is_ascii_alphabetic() && !"aeiou".contains(c));
        if prev_is_consonant {
            return format!("{stem}ies");
        }
    }
    if snake.ends_with('s')
        || snake.ends_with('x')
        || snake.ends_with('z')
        || snake.ends_with("ch")
        || snake.ends_with("sh")
    {
        return format!("{snake}es");
    }
    format!("{snake}s")
}

/// Strips a raw-identifier prefix (`r#type` -> `type`).
pub(crate) fn strip_raw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// `true` for a valid SQL identifier: `[A-Za-z_][A-Za-z0-9_]*` up
/// to 63 bytes (Postgres truncates longer identifiers, silently
/// aliasing distinct names), mirroring
/// `relora_core::sql::quote_ident` validation so bad names fail at
/// derive time instead of query time.
pub(crate) fn is_valid_ident(name: &str) -> bool {
    if name.len() > 63 {
        return false;
    }
    let mut chars = name.chars();
    match chars.next() {
        Some(first) => {
            (first.is_ascii_alphabetic() || first == '_')
                && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        }
        None => false,
    }
}

/// Converts a `snake_case` relation name to the `PascalCase`
/// suffix of its marker type: `edited_posts` -> `EditedPosts`
/// (marker `UserEditedPosts` on model `User`). Empty segments
/// (double underscores) contribute nothing, so `a__b` and `a_b`
/// collide — validation rejects that pair.
pub(crate) fn pascal_case(snake: &str) -> String {
    let mut out = String::with_capacity(snake.len());
    for segment in snake.split('_') {
        let mut chars = segment.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snake_case_conversions() {
        assert_eq!(snake_case("User"), "user");
        assert_eq!(snake_case("UserProfile"), "user_profile");
        assert_eq!(snake_case("HTTPServer"), "http_server");
        assert_eq!(snake_case("UserID"), "user_id");
        assert_eq!(snake_case("A"), "a");
        assert_eq!(snake_case("already_snake"), "already_snake");
    }

    #[test]
    fn pascal_case_conversions() {
        assert_eq!(pascal_case("posts"), "Posts");
        assert_eq!(pascal_case("edited_posts"), "EditedPosts");
        assert_eq!(pascal_case("posts2"), "Posts2");
        assert_eq!(pascal_case("a__b"), pascal_case("a_b"));
    }

    #[test]
    fn pluralization() {
        assert_eq!(pluralize("user"), "users");
        assert_eq!(pluralize("category"), "categories");
        assert_eq!(pluralize("day"), "days");
        assert_eq!(pluralize("status"), "statuses");
        assert_eq!(pluralize("box"), "boxes");
        assert_eq!(pluralize("church"), "churches");
        assert_eq!(pluralize("user_profile"), "user_profiles");
    }

    #[test]
    fn screaming_and_ident() {
        assert_eq!(screaming_snake_case("created_at"), "CREATED_AT");
        assert_eq!(screaming_snake_case("r#type"), "TYPE");
        assert!(is_valid_ident("users"));
        assert!(is_valid_ident("_x9"));
        assert!(!is_valid_ident(""));
        assert!(!is_valid_ident("9x"));
        assert!(!is_valid_ident("a b"));
        assert!(!is_valid_ident("a\"b"));
        assert!(is_valid_ident(&"a".repeat(63)));
        assert!(!is_valid_ident(&"a".repeat(64)));
        assert_eq!(strip_raw("r#type"), "type");
        assert_eq!(strip_raw("type"), "type");
    }
}

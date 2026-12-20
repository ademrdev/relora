//! Cross-checks of relation declarations against the model's
//! fields: name shape/uniqueness, collisions with fields,
//! column constants and generated methods, key-column shape,
//! and the source-side key column existing. The target-side
//! key column is const-asserted during code generation (the
//! derive cannot see the target's fields).

use crate::naming::{is_valid_ident, screaming_snake_case, strip_raw};
use crate::parse::FieldDef;
use crate::relation::{RelationDef, RelationKindDef};

/// Method names the derive already generates (or will generate
/// per unique column), which a relation accessor must not
/// shadow. Checked now so 3.2 accessor generation cannot
/// collide with a declaration accepted today.
const RESERVED_NAMES: &[&str] = &[
    "query",
    "insert",
    "insert_many",
    "insert_on_conflict",
    "find",
    "find_or_fail",
    "update",
    "save",
    "delete_by_id",
    "delete",
    "force_delete_by_id",
    "force_delete",
    "restore_by_id",
    "restore",
    // `Loaded` inherent/trait methods an eager accessor would
    // shadow or clash with (inherent methods win over the
    // generated accessor trait, silently returning the model).
    "model",
    "into_model",
    "included_count",
    "relation_many",
    "relation_one",
    "relation_slot",
    "as_ref",
    "clone",
    // `Model` trait methods an inherent accessor would shadow.
    "values",
    "value_at",
    "from_values",
    "pk_value",
    "new_values",
    "update_values",
    "relation",
    // Descriptor constants `TABLE` / `RELATIONS` would shadow
    // the `Model::TABLE` / `Model::RELATIONS` associated
    // constants (`User::TABLE` would stop naming the table
    // metadata), so the snake_case names are reserved too.
    "table",
    "relations",
];

/// Rust keywords (strict and reserved) that cannot name the
/// generated accessor method.
const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "static", "struct", "super", "trait", "true", "try", "type", "unsafe",
    "use", "where", "while", "abstract", "become", "box", "do", "final", "macro", "override",
    "priv", "typeof", "unsized", "virtual", "yield", "gen",
];

/// Cross-checks relation declarations against the model's
/// fields: name shape/uniqueness, collisions with fields,
/// column constants and generated methods, key-column shape,
/// and the source-side key column existing.
///
/// # Errors
///
/// Spanned at the offending declaration.
pub(crate) fn validate_relations(
    relations: &[RelationDef],
    fields: &[FieldDef],
    model_ident: &syn::Ident,
) -> syn::Result<()> {
    let columns: Vec<&FieldDef> = fields.iter().filter(|f| !f.skip()).collect();
    for (index, relation) in relations.iter().enumerate() {
        let err = |message: String| syn::Error::new(relation.span, message);
        validate_name(relation).map_err(&err)?;
        if relations[..index]
            .iter()
            .any(|seen| seen.name == relation.name)
        {
            return Err(err(format!(
                "duplicate relation name {:?}; give one of them an explicit name = \"...\"",
                relation.name
            )));
        }
        // Marker types (`UserPosts`) are generated next to the
        // model: they must not collide with each other (possible
        // via double underscores, `a__b` vs `a_b`) or with the
        // model/companion type names.
        let marker = relation.marker_name(model_ident);
        let model_name = strip_raw(&model_ident.to_string()).to_owned();
        let generated = [marker.clone(), format!("{marker}Relation")];
        if generated.iter().any(|name| {
            *name == model_name
                || *name == format!("New{model_name}")
                || *name == format!("Update{model_name}")
                || relations[..index].iter().any(|seen| {
                    let seen_marker = seen.marker_name(model_ident);
                    *name == seen_marker || *name == format!("{seen_marker}Relation")
                })
        }) {
            return Err(err(format!(
                "relation name {:?} generates marker type {marker}, which collides \
                 with another generated type; rename the relation with name = \"...\"",
                relation.name
            )));
        }
        if fields
            .iter()
            .any(|field| strip_raw(&field.ident.to_string()) == relation.name)
        {
            return Err(err(format!(
                "relation name {:?} collides with a field of the same name; \
                 relations are methods, not fields — rename the relation with name = \"...\"",
                relation.name
            )));
        }
        let const_name = screaming_snake_case(&relation.name);
        if columns
            .iter()
            .any(|field| screaming_snake_case(&field.ident.to_string()) == const_name)
        {
            return Err(err(format!(
                "relation descriptor constant {const_name} collides with a column \
                 constant; rename the relation with name = \"...\""
            )));
        }
        if RESERVED_NAMES.contains(&relation.name.as_str()) || relation.name.starts_with("find_by_")
        {
            return Err(err(format!(
                "relation name {:?} is reserved for a generated model method; \
                 rename the relation with name = \"...\"",
                relation.name
            )));
        }
        for (label, key) in [
            ("foreign_key", Some(&relation.foreign_key)),
            ("local_key", relation.local_key.as_ref()),
        ] {
            if let Some(key) = key
                && !is_valid_ident(key)
            {
                return Err(err(format!(
                    "invalid {label} column name {key:?}: expected \
                     [A-Za-z_][A-Za-z0-9_]* up to 63 bytes"
                )));
            }
        }
        // Source-side key column must exist on this model; the
        // target-side column is const-asserted in codegen.
        let source_key = match relation.kind {
            RelationKindDef::BelongsTo => Some(("foreign_key", &relation.foreign_key)),
            RelationKindDef::HasMany | RelationKindDef::HasOne => {
                relation.local_key.as_ref().map(|key| ("local_key", key))
            }
        };
        if let Some((label, key)) = source_key
            && !columns.iter().any(|field| &field.column == key)
        {
            return Err(err(format!(
                "{} {label} {key:?} is not a column of this model; keys are \
                 database column names (see #[relora(column = \"...\")])",
                relation.kind.as_str()
            )));
        }
    }
    Ok(())
}

/// Relation names become accessor methods, so they must be
/// `snake_case` identifiers and not keywords.
fn validate_name(relation: &RelationDef) -> Result<(), String> {
    let name = &relation.name;
    let mut chars = name.chars();
    let shape_ok = chars.next().is_some_and(|first| first.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if !shape_ok {
        return Err(format!(
            "invalid relation name {name:?}: expected snake_case starting with a \
             lowercase letter, e.g. name = \"posts\""
        ));
    }
    if KEYWORDS.contains(&name.as_str()) {
        return Err(format!(
            "relation name {name:?} is a Rust keyword and cannot name the \
             generated accessor method; rename the relation with name = \"...\""
        ));
    }
    Ok(())
}

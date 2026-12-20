//! Code generation for relation declarations: typed
//! `Relation<Source, Target, Marker>` descriptor constants, the
//! per-relation marker types (generic over their nested include
//! set, so nested includes record the tree in the type), lazy
//! accessor methods on the model (`user.posts(&db).await`),
//! eager accessors on `Loaded<Model, I>` (only for included
//! relations, returning target rows carrying their nested set),
//! the `Model::RELATIONS` slice built from the descriptors, and
//! the target-side key-column const assertion.

use proc_macro2::TokenStream;
use quote::{format_ident, quote, quote_spanned};

use crate::parse::{FieldDef, ModelDef};
use crate::relation::{RelationDef, RelationKindDef};

/// Marker types, descriptor constants, lazy methods, `Loaded`
/// accessors, and target-column const assertions.
pub(crate) fn relation_items(model: &ModelDef, pk: &FieldDef) -> TokenStream {
    if model.relations.is_empty() {
        return TokenStream::new();
    }
    let markers = model
        .relations
        .iter()
        .map(|relation| marker_type(model, relation, pk));
    let consts = model
        .relations
        .iter()
        .map(|relation| descriptor_const(model, relation, pk));
    let lazy = model
        .relations
        .iter()
        .map(|relation| lazy_method(model, relation));
    let accessors = model
        .relations
        .iter()
        .map(|relation| loaded_accessor(model, relation));
    let asserts = model
        .relations
        .iter()
        .map(|relation| target_assert(model, relation));
    let ident = &model.ident;
    quote! {
        #(#markers)*
        impl #ident {
            #(#consts)*
            #(#lazy)*
        }
        #(#accessors)*
        #(#asserts)*
    }
}

/// The per-relation marker type (`UserPosts`): recorded in
/// `Loaded` include sets so two relations to the same target
/// stay distinct and non-included accessors fail to compile.
/// Generic over the nested include set (`UserPosts<(PostComments,)>`
/// when nested relations were included on the target; plain
/// `UserPosts` is `UserPosts<()>`), with manual trait impls so
/// no bounds leak onto the nested set. The `IncludeMarker` impl
/// is what lets `Relation::then` build the nested form, and
/// the `RelationMarker` impl records the relation metadata and
/// loaded slot shape that loading validates descriptors
/// against.
fn marker_type(model: &ModelDef, relation: &RelationDef, pk: &FieldDef) -> TokenStream {
    let krate = &model.krate;
    let vis = &model.vis;
    let marker = format_ident!("{}", relation.marker_name(&model.ident));
    let doc = format!(
        "Include marker for the `{}` relation on `{}` (`{}::{}`): \\
         appears in `Loaded<{}, ({}, ..)>` include sets when the \\
         relation is eager-loaded with `include`, carrying its \\
         nested include set (`{}<(..)>`) when nested relations \\
         were included with `then`.",
        relation.name,
        model.ident,
        model.ident,
        relation.const_name(),
        model.ident,
        marker,
        marker,
    );
    let marker_name = marker.to_string();
    let target = &relation.target;
    let slot_type = match relation.kind {
        RelationKindDef::HasMany => {
            quote! { ::std::vec::Vec<#krate::core::Loaded<#target, __Nested>> }
        }
        RelationKindDef::HasOne | RelationKindDef::BelongsTo => {
            quote! { ::core::option::Option<#krate::core::Loaded<#target, __Nested>> }
        }
    };
    let meta = meta_expr(model, relation, pk);
    quote! {
        #[doc = #doc]
        #vis struct #marker<__Nested = ()>(
            ::core::marker::PhantomData<fn() -> __Nested>,
        );

        impl<__Nested> ::core::fmt::Debug for #marker<__Nested> {
            fn fmt(&self, f: &mut ::core::fmt::Formatter<'_>) -> ::core::fmt::Result {
                f.write_str(#marker_name)
            }
        }

        impl<__Nested> ::core::clone::Clone for #marker<__Nested> {
            fn clone(&self) -> Self {
                *self
            }
        }

        impl<__Nested> ::core::marker::Copy for #marker<__Nested> {}

        impl<__Nested> ::core::cmp::PartialEq for #marker<__Nested> {
            fn eq(&self, _other: &Self) -> bool {
                true
            }
        }

        impl<__Nested> ::core::cmp::Eq for #marker<__Nested> {}

        impl<__Nested> ::core::hash::Hash for #marker<__Nested> {
            fn hash<__H: ::core::hash::Hasher>(&self, _state: &mut __H) {}
        }

        impl<__Current, __Nested> #krate::core::IncludeMarker<__Nested>
            for #marker<__Current>
        where
            __Nested: #krate::core::IncludeSet,
        {
            type Entry = #marker<__Nested>;
        }

        impl<__Nested> #krate::core::RelationMarker for #marker<__Nested>
        where
            __Nested: #krate::core::IncludeSet,
        {
            type Slot = #slot_type;
            const META: #krate::core::RelationMeta = #meta;
        }
    }
}

/// One typed descriptor constant (`User::POSTS`).
fn descriptor_const(model: &ModelDef, relation: &RelationDef, _pk: &FieldDef) -> TokenStream {
    let krate = &model.krate;
    let vis = &model.vis;
    let const_name = relation.const_name();
    let marker = format_ident!("{}", relation.marker_name(&model.ident));
    let target = &relation.target;
    let doc = format!(
        "Typed descriptor for the `{}` relation (`{}` to `{}`); \
         pass it to `include` for eager loading, or call `.then(..)` \
         on it to also eager-load relations of the target.",
        relation.name,
        relation.kind.as_str(),
        target
            .segments
            .last()
            .map_or_else(String::new, |s| s.ident.to_string()),
    );
    quote! {
        #[doc = #doc]
        #vis const #const_name: #krate::core::Relation<Self, #target, #marker> =
            #krate::core::Relation::__from_derive(
                <#marker as #krate::core::RelationMarker>::META,
            );
    }
}

/// Lazy accessor on the model: `user.posts(&db).await`,
/// `post.author(&db).await`. One query per call — prefer
/// `include` when loading for many parents.
fn lazy_method(model: &ModelDef, relation: &RelationDef) -> TokenStream {
    let krate = &model.krate;
    let vis = &model.vis;
    let name = format_ident!("{}", relation.name);
    let const_name = relation.const_name();
    let target = &relation.target;
    let (return_type, loader, doc) = match relation.kind {
        RelationKindDef::HasMany => (
            quote! { #krate::core::Result<::std::vec::Vec<#krate::core::Loaded<#target>>> },
            quote! { load_relation_many },
            format!(
                "Loads the `{}` relation for this row (one query; \
                 soft-deleted targets excluded, ordered by target \
                 primary key). For many parents, eager-load with \
                 `include({}::{})` instead of calling this in a loop.",
                relation.name, model.ident, const_name,
            ),
        ),
        RelationKindDef::HasOne | RelationKindDef::BelongsTo => (
            quote! {
                #krate::core::Result<::core::option::Option<#krate::core::Loaded<#target>>>
            },
            quote! { load_relation_one },
            format!(
                "Loads the `{}` relation for this row (one query, or \
                 none when the foreign key is null; soft-deleted \
                 targets excluded). More than one matching row is \
                 an error. For many parents, eager-load with \
                 `include({}::{})` instead of calling this in a loop.",
                relation.name, model.ident, const_name,
            ),
        ),
    };
    let errors = "Returns a database/decode error, or `Error::MultipleRows` \
                  when a to-one relation matches more than one row.";
    quote! {
        #[doc = #doc]
        ///
        /// # Errors
        ///
        #[doc = #errors]
        #vis async fn #name(
            &self,
            executor: &impl #krate::core::Executor,
        ) -> #return_type {
            #krate::core::#loader(self, Self::#const_name, executor).await
        }
    }
}

/// Eager accessor for `Loaded<Model, I>`, available only when
/// the include set `I` contains this relation's marker —
/// calling it on a row that did not `include` the relation is a
/// compile error. Never queries.
///
/// The accessor is a generated trait (`UserPostsRelation`), not
/// an inherent impl: `Loaded` is a foreign type, so orphan
/// rules forbid inherent impls on `Loaded<User, I>` in the
/// user's crate. Call sites import the trait (like Diesel's
/// association traits); method resolution then prefers it over
/// the lazy `user.posts(&db)` reached through `Deref`. The
/// trait's `__Nested` parameter is inferred from the marker in
/// the include set (`UserPosts<J>` yields `Loaded<Post, J>`),
/// so nested accessors exist exactly when nested relations
/// were included; including the relation twice (in any form)
/// makes `__Nested` ambiguous and the call does not compile.
fn loaded_accessor(model: &ModelDef, relation: &RelationDef) -> TokenStream {
    let krate = &model.krate;
    let ident = &model.ident;
    let vis = &model.vis;
    let name = format_ident!("{}", relation.name);
    let marker = format_ident!("{}", relation.marker_name(&model.ident));
    let trait_name = format_ident!("{}Relation", relation.marker_name(&model.ident));
    let target = &relation.target;
    let (return_type, slot_expr, doc) = match relation.kind {
        RelationKindDef::HasMany => (
            quote! { &[#krate::core::Loaded<#target, __Nested>] },
            quote! { self.relation_slot::<#marker<__Nested>, __Idx>().as_slice() },
            format!(
                "The eager-loaded `{}` relation (ordered by target \
                 primary key). Only available because this row was \
                 fetched with `include({}::{})`; never queries.",
                relation.name,
                model.ident,
                relation.const_name(),
            ),
        ),
        RelationKindDef::HasOne | RelationKindDef::BelongsTo => (
            quote! { ::core::option::Option<&#krate::core::Loaded<#target, __Nested>> },
            quote! { (&**self.relation_slot::<#marker<__Nested>, __Idx>()).as_ref() },
            format!(
                "The eager-loaded `{}` relation, or `None` when no \
                 row matches (or the foreign key is null). Only \
                 available because this row was fetched with \
                 `include({}::{})`; never queries.",
                relation.name,
                model.ident,
                relation.const_name(),
            ),
        ),
    };
    let trait_doc = format!(
        "Eager accessor for the `{}` relation on `Loaded<{}, I>`: \
         import this trait to call `.{ }()` on rows fetched with \
         `include({}::{})`. Rows that did not include the \
         relation do not implement it, so the call is a compile \
         error.",
        relation.name,
        model.ident,
        relation.name,
        model.ident,
        relation.const_name(),
    );
    quote! {
        #[doc = #trait_doc]
        #vis trait #trait_name<__Idx, __Nested>
        where
            __Nested: #krate::core::IncludeSet + 'static,
        {
            #[doc = #doc]
            fn #name(&self) -> #return_type;
        }

        impl<__I, __Idx, __Nested> #trait_name<__Idx, __Nested>
            for #krate::core::Loaded<#ident, __I>
        where
            __I: #krate::core::Includes<#marker<__Nested>, __Idx>,
            __Nested: #krate::core::IncludeSet + 'static,
        {
            fn #name(&self) -> #return_type {
                #slot_expr
            }
        }
    }
}

/// Const assertion that the target-side key column exists on the
/// target model (the derive cannot see the target's fields).
fn target_assert(model: &ModelDef, relation: &RelationDef) -> TokenStream {
    let krate = &model.krate;
    // Target-side key column: foreign_key for has_*, an explicit
    // local_key for belongs_to. A defaulted belongs_to local_key
    // instead asserts the target has a primary key to default to.
    let target = &relation.target;
    let target_column = match relation.kind {
        RelationKindDef::HasMany | RelationKindDef::HasOne => {
            Some(("foreign_key", relation.foreign_key.as_str()))
        }
        RelationKindDef::BelongsTo => relation.local_key.as_deref().map(|key| ("local_key", key)),
    };
    if let Some((label, column)) = target_column {
        let message = format!(
            "relora {} relation `{}`: {label} column `{column}` does not exist \
             on the target model; keys are database column names",
            relation.kind.as_str(),
            relation.name,
        );
        quote_spanned! { relation.span =>
            const _: () = assert!(
                #krate::core::relation_column_exists(
                    <#target as #krate::core::Model>::TABLE,
                    #column,
                ),
                #message,
            );
        }
    } else {
        let message = format!(
            "relora belongs_to relation `{}`: target model has no primary-key \
             column to default local_key to; set local_key explicitly",
            relation.name,
        );
        quote_spanned! { relation.span =>
            const _: () = assert!(
                <#target as #krate::core::Model>::TABLE.primary_key().is_some(),
                #message,
            );
        }
    }
}

/// `Model::RELATIONS` associated constant, built from the
/// descriptor constants so the two views cannot drift.
pub(crate) fn relations_const(model: &ModelDef) -> TokenStream {
    let krate = &model.krate;
    let metas = model.relations.iter().map(|relation| {
        let const_name = relation.const_name();
        quote! { Self::#const_name.meta() }
    });
    quote! {
        const RELATIONS: &'static [#krate::core::RelationMeta] = &[#(#metas),*];
    }
}

/// `RelationMeta::__from_derive(...)` expression for one
/// declaration,
/// resolving the `local_key` default: the source primary-key
/// column for `has_many`/`has_one` (known here), the target
/// primary-key column for `belongs_to` (read from the target's
/// static metadata in const context).
fn meta_expr(model: &ModelDef, relation: &RelationDef, pk: &FieldDef) -> TokenStream {
    let krate = &model.krate;
    let name = &relation.name;
    let variant = format_ident!("{}", relation.kind.variant());
    let target = &relation.target;
    let foreign_key = &relation.foreign_key;
    let local_key: TokenStream = match (&relation.local_key, relation.kind) {
        (Some(key), _) => quote! { #key },
        (None, RelationKindDef::HasMany | RelationKindDef::HasOne) => {
            let pk_column = &pk.column;
            quote! { #pk_column }
        }
        (None, RelationKindDef::BelongsTo) => quote! {
            match <#target as #krate::core::Model>::TABLE.primary_key() {
                ::core::option::Option::Some(__column) => __column.name,
                // Unreachable in a compiling program: the
                // generated const assertion rejects a target
                // without a primary key.
                ::core::option::Option::None => "",
            }
        },
    };
    quote! {
        #krate::core::RelationMeta::__from_derive(
            #name,
            #krate::core::RelationKind::#variant,
            <#target as #krate::core::Model>::TABLE.name,
            #foreign_key,
            #local_key,
        )
    }
}

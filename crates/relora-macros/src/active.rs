//! Generation of inherent Active Record forwarding methods.
//!
//! The real implementations are default methods on
//! `relora_core::ActiveRecord` (blanket-implemented for every
//! model). These inherent forwards exist so `User::insert(&db,
//! new)` works without importing the trait; generic code should
//! bound on `ActiveRecord` instead.

use proc_macro2::TokenStream;
use quote::{format_ident, quote};

use crate::parse::{FieldDef, ModelDef};

/// Generates `impl User { query/insert/find/... }` forwarding to
/// the `ActiveRecord` trait defaults.
pub(crate) fn active_methods(model: &ModelDef, pk: &FieldDef) -> TokenStream {
    let krate = &model.krate;
    let ident = &model.ident;
    let vis = &model.vis;
    let new_ident = format_ident!("New{ident}");
    let update_ident = format_ident!("Update{ident}");
    let pk_ty = &pk.ty;
    quote! {
        impl #ident {
            /// Starts a typed query builder for this model.
            /// Soft-deleted rows are excluded by default.
            #vis fn query() -> #krate::core::Query<Self> {
                #krate::core::Query::new()
            }

            /// Inserts a new row and returns it as stored
            /// (generated keys, defaults, and timestamps filled).
            ///
            /// # Errors
            ///
            /// Returns a database error, e.g. a unique-constraint
            /// violation.
            #vis async fn insert(
                executor: &impl #krate::core::Executor,
                new: #new_ident,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::insert(executor, new).await
            }

            /// Inserts many rows (chunked multi-row statements)
            /// and returns them as stored. Empty input runs no
            /// query.
            ///
            /// # Errors
            ///
            /// Returns a database error on the first failing
            /// chunk.
            #vis async fn insert_many(
                executor: &impl #krate::core::Executor,
                rows: ::std::vec::Vec<#new_ident>,
            ) -> #krate::core::Result<::std::vec::Vec<Self>> {
                <Self as #krate::core::ActiveRecord>::insert_many(executor, rows).await
            }

            /// Starts an upsert on the given unique column:
            /// finish with `do_nothing()`, `do_update(update)`,
            /// or `do_update_excluded()`.
            #vis fn insert_on_conflict<'a, E, T>(
                executor: &'a E,
                new: #new_ident,
                column: #krate::core::Column<Self, T>,
            ) -> #krate::core::Upsert<'a, Self, E>
            where
                E: #krate::core::Executor,
            {
                <Self as #krate::core::ActiveRecord>::insert_on_conflict(
                    executor, new, column,
                )
            }

            /// Finds a row by primary key, or `None`.
            /// Soft-deleted rows are not found.
            ///
            /// # Errors
            ///
            /// Returns a database error.
            #vis async fn find(
                executor: &impl #krate::core::Executor,
                pk: #pk_ty,
            ) -> #krate::core::Result<::core::option::Option<Self>> {
                <Self as #krate::core::ActiveRecord>::find(executor, pk).await
            }

            /// Finds a row by primary key.
            ///
            /// # Errors
            ///
            /// Returns `Error::NotFound` when no (non-trashed)
            /// row matches, or a database error.
            #vis async fn find_or_fail(
                executor: &impl #krate::core::Executor,
                pk: #pk_ty,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::find_or_fail(executor, pk).await
            }

            /// Applies a partial update by primary key and
            /// returns the stored row. `updated_at`/`version`
            /// bumps always apply.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` when the row is missing
            /// or soft-deleted, or a database error.
            #vis async fn update(
                executor: &impl #krate::core::Executor,
                pk: #pk_ty,
                update: #update_ident,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::update(executor, pk, update).await
            }

            /// Saves this instance (all columns except the
            /// primary key, generated, `created_at`, and
            /// `deleted_at`), with an optimistic-lock version
            /// check when the model has a version column.
            /// Soft-deleted rows never match: saving a trashed
            /// instance conflicts instead of resurrecting it.
            /// Returns the stored row.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` on a stale version or
            /// a missing/soft-deleted row, or a database error.
            #vis async fn save(
                &self,
                executor: &impl #krate::core::Executor,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::save(self, executor).await
            }

            /// Deletes the row with the given primary key
            /// (soft-delete when the model supports it) and
            /// returns it as stored after the delete.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` when the row is missing
            /// or already trashed, or a database error.
            #vis async fn delete_by_id(
                executor: &impl #krate::core::Executor,
                pk: #pk_ty,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::delete_by_id(executor, pk).await
            }

            /// Deletes this instance's row; see `delete_by_id`.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` when the row is missing
            /// or already trashed, or a database error.
            #vis async fn delete(
                &self,
                executor: &impl #krate::core::Executor,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::delete(self, executor).await
            }

            /// Hard-deletes the row with the given primary key,
            /// whatever its trashed state.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` when the row does not
            /// exist, or a database error.
            #vis async fn force_delete_by_id(
                executor: &impl #krate::core::Executor,
                pk: #pk_ty,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::force_delete_by_id(executor, pk)
                    .await
            }

            /// Hard-deletes this instance's row; see
            /// `force_delete_by_id`.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` when the row does not
            /// exist, or a database error.
            #vis async fn force_delete(
                &self,
                executor: &impl #krate::core::Executor,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::force_delete(self, executor).await
            }

            /// Restores the soft-deleted row with the given
            /// primary key.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` when the row is missing
            /// or not trashed, or a database error.
            #vis async fn restore_by_id(
                executor: &impl #krate::core::Executor,
                pk: #pk_ty,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::restore_by_id(executor, pk).await
            }

            /// Restores this instance's row; see `restore_by_id`.
            ///
            /// # Errors
            ///
            /// Returns `Error::Conflict` when the row is missing
            /// or not trashed, or a database error.
            #vis async fn restore(
                &self,
                executor: &impl #krate::core::Executor,
            ) -> #krate::core::Result<Self> {
                <Self as #krate::core::ActiveRecord>::restore(self, executor).await
            }
        }
    }
}

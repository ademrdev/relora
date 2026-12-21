//! Join statement building, pair decoding, and execution
//! for [`super::InnerJoinQuery`] / [`super::LeftJoinQuery`].

use std::fmt::Write as _;

use super::JoinState;
use crate::condition::Condition;
use crate::dialect::Dialect;
use crate::error::{Error, Result};
use crate::executor::Executor;
use crate::model::Model;
use crate::query::Trashed;
use crate::sql::quote_ident;
use crate::statement::{check_column, validate_query_columns};
use crate::value::Value;

/// What a built join statement selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum JoinSelect {
    /// Both models' columns, aliased per side.
    Pairs,
    /// `COUNT(*)` over the joined pairs.
    Count,
    /// `1` with `LIMIT $n`, for existence checks.
    Exists,
}

impl<M: Model, N: Model> JoinState<M, N> {
    /// Validates the join shape before rendering: no row
    /// locking, relation metadata (when relation-based) must
    /// match its marker and the models, every `ON` column must
    /// belong to its side's table, and every filter/match/
    /// ordering column must belong to the side it was added
    /// for — so a condition built from the other model's
    /// column constants is rejected when the name does not
    /// exist on this side.
    fn validate(&self) -> Result<()> {
        if self.base.lock.is_some() {
            return Err(Error::invalid_query(
                "joins do not support row locking (for_update/for_share/skip_locked/no_wait); \
                 lock rows by primary key inside a transaction instead",
            ));
        }
        if let Some((meta, expected)) = self.relation {
            crate::relation_load::validate_relation::<M, N>(meta, expected)?;
        }
        if self.on.is_empty() {
            return Err(Error::invalid_query("join has no ON condition"));
        }
        for (left, right) in &self.on {
            check_column(&M::TABLE, left)?;
            check_column(&N::TABLE, right)?;
        }
        validate_query_columns(&M::TABLE, &self.base.conditions, &[])?;
        validate_query_columns(&N::TABLE, &self.right_conditions, &[])?;
        validate_query_columns(&N::TABLE, &self.match_conditions, &[])?;
        for term in &self.order {
            let table = if term.right { &N::TABLE } else { &M::TABLE };
            check_column(table, term.order.column)?;
        }
        // Limit/offset are validated even by terminals that
        // ignore them (`count`/`exists`), so an out-of-range
        // value is never silently dropped (audit LOW).
        if let Some(limit) = self.base.limit {
            crate::sql::limit_value(limit)?;
        }
        if let Some(offset) = self.base.offset {
            crate::sql::limit_value(offset)?;
        }
        Ok(())
    }

    /// The right side's soft-delete predicate for the `ON`
    /// clause, or `None` when trashed right rows may match.
    /// Rendering it in `ON` (never `WHERE`) is what makes a
    /// trashed right row read as "no match" on a left join
    /// instead of eliminating the left row.
    fn right_trashed_predicate(&self) -> Result<Option<String>> {
        match self.right_trashed {
            Trashed::With => Ok(None),
            Trashed::Exclude => match N::TABLE.soft_delete_column() {
                Some(column) => Ok(Some(format!(
                    "\"t1\".{} IS NULL",
                    quote_ident(column.name)?
                ))),
                None => Ok(None),
            },
            Trashed::Only => match N::TABLE.soft_delete_column() {
                Some(column) => Ok(Some(format!(
                    "\"t1\".{} IS NOT NULL",
                    quote_ident(column.name)?
                ))),
                None => Err(Error::invalid_query(format!(
                    "only_trashed_right requires a soft-delete column; table {} has none",
                    N::TABLE.name
                ))),
            },
        }
    }

    /// Builds the join statement for `select`, with bound
    /// parameters in placeholder order: match-filter values
    /// first (they render in `ON`, before `WHERE`), then
    /// left/right filter values, then limit/offset.
    /// `limit` overrides the builder limit (single-row fetches
    /// cap at two); ordering/limit/offset apply only to
    /// [`JoinSelect::Pairs`].
    pub(super) fn build(
        &self,
        dialect: Dialect,
        select: JoinSelect,
        limit: Option<u64>,
    ) -> Result<(String, Vec<Value>)> {
        self.validate()?;
        // Left soft-delete scope; errors for only_trashed on a
        // model without a soft-delete column.
        let left_conditions = self.base.effective_conditions()?;
        let mut params: Vec<Value> = Vec::new();

        let mut sql = String::from("SELECT ");
        match select {
            JoinSelect::Pairs => sql.push_str(&pair_column_list::<M, N>(&self.on)?),
            JoinSelect::Count => sql.push_str("COUNT(*)"),
            JoinSelect::Exists => sql.push('1'),
        }
        let _ = write!(
            sql,
            " FROM {} AS \"t0\" {} {} AS \"t1\" ON ",
            quote_ident(M::TABLE.name)?,
            self.kind.as_sql(),
            quote_ident(N::TABLE.name)?,
        );
        for (i, (left, right)) in self.on.iter().enumerate() {
            if i > 0 {
                sql.push_str(" AND ");
            }
            let _ = write!(
                sql,
                "\"t0\".{} = \"t1\".{}",
                quote_ident(left)?,
                quote_ident(right)?
            );
        }
        // Match filters and the right soft-delete scope live
        // in ON: they restrict which right rows match without
        // eliminating left rows on a left join.
        let match_sql =
            Condition::write_all_qualified(dialect, &self.match_conditions, &mut params, "t1")?;
        if !match_sql.is_empty() {
            sql.push_str(" AND ");
            sql.push_str(&match_sql);
        }
        if let Some(predicate) = self.right_trashed_predicate()? {
            sql.push_str(" AND ");
            sql.push_str(&predicate);
        }

        // WHERE: left filters + left soft-delete scope, then
        // right filters. A right filter here eliminates
        // unmatched left rows on a left join, as in SQL.
        let left_sql =
            Condition::write_all_qualified(dialect, &left_conditions, &mut params, "t0")?;
        let right_sql =
            Condition::write_all_qualified(dialect, &self.right_conditions, &mut params, "t1")?;
        let mut filters = String::new();
        for part in [left_sql, right_sql] {
            if part.is_empty() {
                continue;
            }
            if !filters.is_empty() {
                filters.push_str(" AND ");
            }
            filters.push_str(&part);
        }
        if !filters.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&filters);
        }

        match select {
            JoinSelect::Pairs => {
                if !self.order.is_empty() {
                    sql.push_str(" ORDER BY ");
                    for (i, term) in self.order.iter().enumerate() {
                        if i > 0 {
                            sql.push_str(", ");
                        }
                        let qualifier = if term.right { "t1" } else { "t0" };
                        sql.push_str(&term.order.to_sql_qualified(dialect, qualifier)?);
                    }
                }
                crate::sql::write_limit_offset(
                    &mut sql,
                    &mut params,
                    dialect,
                    limit,
                    self.base.offset,
                )?;
            }
            JoinSelect::Count => {}
            JoinSelect::Exists => {
                params.push(Value::I64(1));
                sql.push_str(" LIMIT ");
                dialect.write_placeholder(&mut sql, params.len());
            }
        }
        Ok((sql, params))
    }

    /// Fetches joined pairs with the given limit override,
    /// decoding each row positionally: left columns, right
    /// columns, then the `t1_present` marker (see
    /// [`pair_column_list`]). The right side is `None` exactly
    /// when the marker is NULL (an unmatched left-join row);
    /// a matched row is always decoded, so a NULL primary
    /// key in a matched row is a decode error, not `None`.
    pub(super) async fn fetch_pairs(
        &self,
        executor: &impl Executor,
        limit: Option<u64>,
    ) -> Result<Vec<(M, Option<N>)>> {
        let dialect = executor.dialect();
        let (sql, params) = self.build(dialect, JoinSelect::Pairs, limit)?;
        let rows = executor
            .fetch_rows(crate::sql::Sql::from_generated(&sql), params)
            .await?;
        rows.into_iter()
            .map(|row| decode_pair::<M, N>(dialect, row))
            .collect()
    }

    /// Counts joined pairs; ordering/limit/offset ignored.
    pub(super) async fn count_pairs(&self, executor: &impl Executor) -> Result<u64> {
        let (sql, params) = self.build(executor.dialect(), JoinSelect::Count, None)?;
        let count = executor
            .fetch_scalar_i64(crate::sql::Sql::from_generated(&sql), params)
            .await?;
        match count {
            Some(value) => {
                u64::try_from(value).map_err(|_| Error::decode("count", "negative row count"))
            }
            None => Err(Error::decode("count", "count query returned no row")),
        }
    }

    /// Whether at least one joined pair matches.
    pub(super) async fn exists_pair(&self, executor: &impl Executor) -> Result<bool> {
        let (sql, params) = self.build(executor.dialect(), JoinSelect::Exists, None)?;
        Ok(executor
            .fetch_scalar_i64(crate::sql::Sql::from_generated(&sql), params)
            .await?
            .is_some())
    }
}

/// The `SELECT` list for a pair fetch: every left column as
/// `"t0"."col" AS "t0_col"`, then every right column as
/// `"t1"."col" AS "t1_col"`, each side in metadata order,
/// then one presence marker `"t1_present"`. Aliases
/// disambiguate same-named columns; decoding is positional,
/// so an alias Postgres truncates at 63 bytes (a column name
/// near the limit) is harmless. The alias is built from the
/// already-validated column name, never from caller input.
///
/// The marker re-evaluates the `ON` equalities:
/// `("t0"."id" = "t1"."author_id") AS "t1_present"`. It is
/// `true` exactly when a right row matched (the equality
/// held, so both keys were non-NULL) and NULL on a
/// null-extended left-join row. Decoding presence from the
/// marker — instead of "right primary key is NULL" — means a
/// *matched* right row whose primary-key column is NULL
/// (schema without a primary-key constraint) is decoded and
/// fails loudly, never silently read as `None` (audit
/// MEDIUM). It also works for hand-written metadata with no
/// primary key, where an all-NULL matched row is `Some`.
fn pair_column_list<M: Model, N: Model>(on: &[(&'static str, &'static str)]) -> Result<String> {
    let mut parts: Vec<String> = Vec::new();
    for (qualifier, table) in [("t0", &M::TABLE), ("t1", &N::TABLE)] {
        for column in table.columns {
            parts.push(format!(
                "\"{qualifier}\".{} AS \"{qualifier}_{}\"",
                quote_ident(column.name)?,
                column.name
            ));
        }
    }
    if parts.is_empty() {
        return Err(Error::invalid_query(
            "join models declare no columns to select",
        ));
    }
    let mut marker = String::from("(");
    for (i, (left, right)) in on.iter().enumerate() {
        if i > 0 {
            marker.push_str(" AND ");
        }
        let _ = write!(
            marker,
            "\"t0\".{} = \"t1\".{}",
            quote_ident(left)?,
            quote_ident(right)?
        );
    }
    marker.push_str(") AS \"t1_present\"");
    parts.push(marker);
    Ok(parts.join(", "))
}

/// Decodes one fetched row into a pair; see
/// [`JoinState::fetch_pairs`] for the `None` rule.
fn decode_pair<M: Model, N: Model>(
    dialect: Dialect,
    row: crate::executor::RawRow,
) -> Result<(M, Option<N>)> {
    let left_len = M::TABLE.columns.len();
    let right_len = N::TABLE.columns.len();
    let mut values = row.into_values();
    if values.len() != left_len + right_len + 1 {
        return Err(Error::decode(
            N::TABLE.name,
            format!(
                "join row has {} values, expected {} ({} left + {} right + presence marker)",
                values.len(),
                left_len + right_len + 1,
                left_len,
                right_len
            ),
        ));
    }
    let marker = values
        .pop()
        .ok_or_else(|| Error::decode(N::TABLE.name, "join row has no presence marker"))?;
    let present = match marker {
        // SQLite has no boolean storage class: the marker
        // equality decodes as integer 1/0 there.
        Value::Bool(true) | Value::I64(1) => true,
        // NULL: null-extended left-join row. `false` cannot
        // occur (a false equality does not match), but treat
        // it as absent rather than fabricating a row.
        Value::Bool(false) | Value::I64(0) | Value::Null => false,
        other => {
            return Err(Error::decode(
                N::TABLE.name,
                format!(
                    "join presence marker must be boolean or NULL, found {}",
                    other.type_name()
                ),
            ));
        }
    };
    let right_values = values.split_off(left_len);
    let coerce = |table: &crate::meta::TableMeta, values: Vec<Value>| {
        values
            .into_iter()
            .zip(table.columns.iter())
            .map(|(value, column)| dialect.coerce_decoded(column, value))
            .collect::<Result<Vec<_>>>()
    };
    let left = M::from_values(coerce(&M::TABLE, values)?)?;
    let right = if present {
        Some(N::from_values(coerce(&N::TABLE, right_values)?)?)
    } else {
        None
    };
    Ok((left, right))
}

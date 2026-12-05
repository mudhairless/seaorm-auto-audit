//! Pruning the audit trail: an explicit operation the caller runs.
//!
//! The crate never prunes on write and never schedules anything. An audit
//! trail exists to be kept, so removing rows from it is a decision the
//! application makes on purpose, in its own maintenance job or admin tool,
//! by calling [`prune`].
//!
//! A prune always reports: both modes return the rows in question, oldest
//! first. [`PruneMode::DryRun`] returns the rows the policy selects and
//! deletes nothing, so the first run of a new policy is inspectable before
//! it is trusted. [`PruneMode::Delete`] removes the rows inside a
//! transaction and returns the rows it removed, so pruning and backing up
//! are one step: the caller can write the returned rows wherever removed
//! history is kept.
//!
//! [`prune_count`] reports how many rows a policy would select without
//! loading the full row vector into the delete path.

use std::collections::HashSet;
use std::time::Duration;

use sea_orm::{
    ColumnTrait, ConnectionTrait, DbErr, EntityTrait, QueryFilter, QueryOrder, TransactionSession,
    TransactionTrait,
};
use uuid::Uuid;

use crate::audits;

const EMPTY_POLICY_MESSAGE: &str = "seaorm-auto-audit: a prune policy must set `keep_latest` or `older_than` — \
             refusing to prune by no rule at all";

/// How much of the audit trail to keep.
///
/// The two rules combine as a union: a row is pruned when it is older than
/// `older_than`, or when it falls beyond the `keep_latest` most recent rows
/// for its (table, id) pair, or both. At least one rule must be set; a
/// policy with neither is refused rather than treated as licence to prune
/// by no rule at all.
///
/// The builder is the recommended way to construct a policy because it
/// refuses to finish with neither rule set:
///
/// ```
/// # use std::time::Duration;
/// # use seaorm_auto_audit::PrunePolicy;
/// let policy = PrunePolicy::builder()
///     .keep_latest(100)
///     .older_than(Duration::from_secs(86_400 * 30))
///     .build()
///     .unwrap();
/// assert_eq!(policy.keep_latest, Some(100));
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrunePolicy {
    /// Keep only this many of the most recent audits per (table, id).
    /// `Some(0)` keeps none of them.
    pub keep_latest: Option<u64>,
    /// Remove audits older than this age, measured from now.
    pub older_than: Option<Duration>,
}

impl PrunePolicy {
    /// A policy that keeps the `keep` most recent audits per (table, id).
    pub fn keep_latest(keep: u64) -> Self {
        Self {
            keep_latest: Some(keep),
            older_than: None,
        }
    }

    /// A policy that removes audits older than `age`.
    pub fn older_than(age: Duration) -> Self {
        Self {
            keep_latest: None,
            older_than: Some(age),
        }
    }

    /// Starts a builder for a policy.
    ///
    /// This is the recommended way to construct a policy. [`PrunePolicyBuilder::build`]
    /// returns an error when neither rule was set, so a bad policy is caught at
    /// construction time rather than at prune time.
    pub fn builder() -> PrunePolicyBuilder {
        PrunePolicyBuilder::default()
    }
}

/// Builds a [`PrunePolicy`].
///
/// Obtain one from [`PrunePolicy::builder`]. The builder keeps the public
/// fields and constructors of [`PrunePolicy`] available; it is the
/// recommended path, not a replacement.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PrunePolicyBuilder {
    keep_latest: Option<u64>,
    older_than: Option<Duration>,
}

impl PrunePolicyBuilder {
    /// Keeps only this many of the most recent audits per (table, id).
    /// `0` keeps none of them.
    pub fn keep_latest(mut self, keep: u64) -> Self {
        self.keep_latest = Some(keep);
        self
    }

    /// Removes audits older than `age`, measured from now.
    pub fn older_than(mut self, age: Duration) -> Self {
        self.older_than = Some(age);
        self
    }

    /// Builds the policy.
    ///
    /// # Errors
    ///
    /// Returns an error when neither rule was set, with the same message
    /// [`prune`] uses for an empty policy.
    pub fn build(self) -> Result<PrunePolicy, DbErr> {
        let policy = PrunePolicy {
            keep_latest: self.keep_latest,
            older_than: self.older_than,
        };
        if policy.keep_latest.is_none() && policy.older_than.is_none() {
            return Err(DbErr::Custom(EMPTY_POLICY_MESSAGE.to_owned()));
        }
        Ok(policy)
    }
}

/// Whether a [`prune`] run only reports, or reports and deletes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PruneMode {
    /// Return the rows the policy selects; delete nothing.
    DryRun,
    /// Delete the rows the policy selects, inside a transaction, and
    /// return the rows that were removed.
    Delete,
}

/// How many audit rows a [`PrunePolicy`] selects.
///
/// The counts come from the same selected-row set that [`prune`] would act
/// on. A row selected by both rules counts once in `total`, which matches
/// the number of rows [`prune`] would delete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PruneCounts {
    /// Rows selected by the `older_than` rule.
    pub by_age: u64,
    /// Rows selected by the `keep_latest` rule.
    pub by_keep_latest: u64,
    /// Distinct rows selected by either rule.
    pub total: u64,
}

struct Selection {
    rows: Vec<audits::Model>,
    by_age: u64,
    by_keep_latest: u64,
}

fn ensure_policy(policy: &PrunePolicy) -> Result<(), DbErr> {
    if policy.keep_latest.is_none() && policy.older_than.is_none() {
        return Err(DbErr::Custom(EMPTY_POLICY_MESSAGE.to_owned()));
    }
    Ok(())
}

async fn select<C>(db: &C, policy: &PrunePolicy) -> Result<Selection, DbErr>
where
    C: ConnectionTrait,
{
    ensure_policy(policy)?;

    let mut doomed: Vec<audits::Model> = Vec::new();
    let mut seen: HashSet<Uuid> = HashSet::new();
    let mut by_age: u64 = 0;
    let mut by_keep_latest: u64 = 0;

    if let Some(age) = policy.older_than {
        let age = chrono::Duration::from_std(age).map_err(|_| {
            DbErr::Custom("seaorm-auto-audit: `older_than` is too large to represent".to_owned())
        })?;
        let cutoff = (chrono::Utc::now() - age).fixed_offset();
        let rows = audits::Entity::find()
            .filter(audits::Column::CreatedAt.lt(cutoff))
            .all(db)
            .await?;
        for row in rows {
            by_age += 1;
            if seen.insert(row.id) {
                doomed.push(row);
            }
        }
    }

    if let Some(keep) = policy.keep_latest {
        let rows = audits::Entity::find()
            .order_by_asc(audits::Column::AuditableTable)
            .order_by_asc(audits::Column::AuditableId)
            .order_by_desc(audits::Column::CreatedAt)
            .order_by_desc(audits::Column::Id)
            .all(db)
            .await?;
        let mut group: Option<(&str, &str)> = None;
        let mut kept: u64 = 0;
        for row in &rows {
            let key = (row.auditable_table.as_str(), row.auditable_id.as_str());
            if group != Some(key) {
                group = Some(key);
                kept = 0;
            }
            kept += 1;
            if kept > keep {
                by_keep_latest += 1;
                if seen.insert(row.id) {
                    doomed.push(row.clone());
                }
            }
        }
    }

    doomed.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(Selection {
        rows: doomed,
        by_age,
        by_keep_latest,
    })
}

/// Counts how many audit rows `policy` would select.
///
/// The result uses the same selection logic as [`prune`]. `by_age` counts
/// rows the `older_than` rule selects, `by_keep_latest` counts rows the
/// keep-latest rule selects, and `total` counts distinct rows selected by
/// either rule. A row selected by both rules counts once in `total`, which
/// matches the number of rows [`prune`] would delete.
///
/// # Errors
///
/// Returns an error when the policy sets neither rule, when `older_than`
/// is too large to represent, or when the database does.
pub async fn prune_count<C>(db: &C, policy: &PrunePolicy) -> Result<PruneCounts, DbErr>
where
    C: ConnectionTrait,
{
    let selection = select(db, policy).await?;
    Ok(PruneCounts {
        by_age: selection.by_age,
        by_keep_latest: selection.by_keep_latest,
        total: selection.rows.len() as u64,
    })
}

/// Prune the `audits` table by `policy`, in the given `mode`.
///
/// Selection is worked out by reading the table: the age rule is one
/// filtered query, and the keep-latest rule walks the whole table ordered
/// by (table, id, newest first). That makes prune an offline maintenance
/// operation rather than something to run on a request path, which is the
/// intent.
///
/// # Errors
///
/// Returns an error when the policy sets neither rule, when `older_than`
/// is too large to represent, or when the database does.
pub async fn prune<C>(
    db: &C,
    policy: &PrunePolicy,
    mode: PruneMode,
) -> Result<Vec<audits::Model>, DbErr>
where
    C: ConnectionTrait + TransactionTrait,
{
    let doomed = select(db, policy).await?.rows;

    match mode {
        PruneMode::DryRun => Ok(doomed),
        PruneMode::Delete => {
            if doomed.is_empty() {
                return Ok(doomed);
            }
            let ids: Vec<Uuid> = doomed.iter().map(|row| row.id).collect();
            let txn = db.begin().await?;
            // Re-read the selected rows inside the transaction, so the rows
            // returned are exactly the rows the delete removes, even if
            // another prune ran in between.
            //
            // Both the re-read and the delete below are sliced by
            // STATEMENT_CHUNK ids. One un-sliced `is_in` list puts one
            // variable per id in a single statement, and SQLite allows at
            // most 32,766 variables, so a prune selecting more than about
            // 32k rows failed the way bulk writes used to. The ids arrive
            // in oldest-first order and each slice keeps that order, so
            // concatenating the slices keeps the returned rows ordered.
            let mut removed = Vec::new();
            for ids in ids.chunks(crate::STATEMENT_CHUNK) {
                let mut chunk = audits::Entity::find()
                    .filter(audits::Column::Id.is_in(ids.to_vec()))
                    .order_by_asc(audits::Column::CreatedAt)
                    .order_by_asc(audits::Column::Id)
                    .all(&txn)
                    .await?;
                removed.append(&mut chunk);
            }
            let removed_ids: Vec<Uuid> = removed.iter().map(|row| row.id).collect();
            for ids in removed_ids.chunks(crate::STATEMENT_CHUNK) {
                audits::Entity::delete_many()
                    .filter(audits::Column::Id.is_in(ids.to_vec()))
                    .exec(&txn)
                    .await?;
            }
            txn.commit().await?;
            Ok(removed)
        }
    }
}

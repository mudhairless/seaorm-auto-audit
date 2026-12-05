//! The shared helper: one implementation of the audit behaviour, used by every
//! auditable entity.
//!
//! Four functions here mirror SeaORM's four lifecycle hooks, and four
//! more (`write_record`, `write_records`, `record_read`, `record_reads`)
//! write audit rows directly, for the writes and reads the hooks
//! cannot see. Per-entity
//! hooks call them and nothing else, so a change to the redaction rules or the
//! audit row shape is one edit in one file.
//!
//! ```ignore
//! impl sea_orm::ActiveModelBehavior for users::ActiveModel {
//!     async fn before_save<C: sea_orm::ConnectionTrait>(self, db: &C, insert: bool) -> Result<Self, sea_orm::DbErr> {
//!         seaorm_auto_audit::before_save::<users::Entity>(self, db, insert).await
//!     }
//!     // ...
//! }
//! ```
//!
//! Or let the macro write the four methods for you:
//!
//! ```ignore
//! seaorm_auto_audit::impl_audit_hooks!(users::Entity, users::ActiveModel);
//! ```

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition, ConnectionTrait, DbErr,
    EntityTrait, Iterable, PrimaryKeyToColumn, QueryFilter, Select,
};
use serde_json::Value as Json;

use crate::auditable::Auditable;
use crate::audits;
use crate::context::{current_comment, is_suspended, with_context};
use crate::id::AuditId;
use crate::record::{AuditAction, AuditRecord};
use crate::redact;
use crate::stash::{StashKey, Stashed, to_json};

/// Capture the state of a row before it is written.
///
/// On an insert there is no "before": the row does not exist yet, and the
/// primary key is not even assigned until the database hands it back. On an
/// update the current row is read and parked on the audit scope, because
/// `after_save` only ever sees the new state.
///
/// The extra `SELECT` runs on the same connection handle as the write, so it
/// joins the write's transaction.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) when no audit scope is active and
/// auditing is not suspended. Also fails when the active model
/// carries no primary key, when the entity's
/// [`Auditable::audit_id`] rejects the
/// row, and with the database's own errors from reading the current
/// row.
pub async fn before_save<E, C>(
    am: E::ActiveModel,
    db: &C,
    insert: bool,
) -> Result<E::ActiveModel, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    if is_suspended() {
        return Ok(am);
    }

    let action = if insert {
        AuditAction::Create
    } else {
        AuditAction::Update
    };
    if !E::audited_actions().contains(&action) {
        return Ok(am);
    }

    // Fail before touching the database when there is no scope: an audited
    // write outside a scope cannot produce a complete audit row.
    with_context(|_| ())?;

    if insert {
        // Nothing to capture: there is no "before".
        return Ok(am);
    }

    let key = StashKey::for_active_model::<E>(&am)?;
    let row = fetch_row::<E, C>(&am, db).await?;
    let stashed = match row {
        Some(model) => Stashed::present::<E>(&model)?,
        None => Stashed::Missing,
    };
    with_context(|ctx| ctx.stash_insert(key, stashed))?;

    Ok(am)
}

/// Record a write that just happened.
///
/// On an insert the audit row holds the new state and no "before". On an
/// update it holds the columns that changed, on both sides, with the
/// redacted columns reconciled so that a credential change shows up as a
/// change without showing the credential. An update that changed nothing
/// writes no audit row.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) when the write happened outside an
/// audit scope (the before-state lives there), when an update finds
/// no parked before-state because the write did not go through
/// [`before_save`], when
/// [`Auditable::audit_id`] rejects the
/// row, and with the database's own errors from writing the audit
/// row.
pub async fn after_save<E, C>(model: E::Model, db: &C, insert: bool) -> Result<E::Model, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    if is_suspended() {
        return Ok(model);
    }

    let action = if insert {
        AuditAction::Create
    } else {
        AuditAction::Update
    };
    if !E::audited_actions().contains(&action) {
        return Ok(model);
    }

    let mut after = to_json::<E>(&model)?;

    let before = if insert {
        redact::prepare_snapshot(
            &mut after,
            E::redacted_columns(),
            E::excluded_columns(),
            E::modified_columns(),
        );
        None
    } else {
        let key = StashKey::for_model::<E>(&model)?;
        let stashed = with_context(|ctx| ctx.stash_take(&key))?;
        match stashed {
            Some(Stashed::Present { mut snapshot, .. }) => {
                redact::prepare_update(
                    &mut snapshot,
                    &mut after,
                    E::redacted_columns(),
                    E::excluded_columns(),
                    E::modified_columns(),
                );
                if redact::holds_no_change(&snapshot, &after) {
                    // The update set every column to the value it already
                    // had: nothing changed, so there is nothing to audit.
                    return Ok(model);
                }
                Some(snapshot)
            }
            Some(Stashed::Missing) => {
                // The row was already gone, so the update changed nothing and
                // there is nothing to audit.
                tracing::warn!(
                    table = E::default().table_name(),
                    "seaorm-auto-audit: update matched no row, no audit row written"
                );
                return Ok(model);
            }
            None => {
                return Err(DbErr::Custom(format!(
                    "seaorm-auto-audit: no before-state for `{}` — the update did not go through \
                     `seaorm_auto_audit::before_save`",
                    E::default().table_name()
                )));
            }
        }
    };

    let record = build_record(
        E::default().table_name(),
        E::audit_id(&model)?,
        action,
        before,
        Some(after),
    )?;
    write_record(db, record).await?;

    Ok(model)
}

/// Capture the state of a row before it is deleted.
///
/// The snapshot is parked rather than written: writing the audit row here
/// would log a change that then fails to happen if the delete fails.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) when no audit scope is active and
/// auditing is not suspended. Also fails when the active model
/// carries no primary key, when the entity's
/// [`Auditable::audit_id`] rejects the
/// row, and with the database's own errors from reading the current
/// row.
pub async fn before_delete<E, C>(am: E::ActiveModel, db: &C) -> Result<E::ActiveModel, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    if is_suspended() {
        return Ok(am);
    }
    if !E::audited_actions().contains(&AuditAction::Delete) {
        return Ok(am);
    }

    // Fail before touching the database when there is no scope.
    with_context(|_| ())?;

    let key = StashKey::for_active_model::<E>(&am)?;
    let row = fetch_row::<E, C>(&am, db).await?;
    let stashed = match row {
        Some(model) => Stashed::present::<E>(&model)?,
        None => Stashed::Missing,
    };
    with_context(|ctx| ctx.stash_insert(key, stashed))?;

    Ok(am)
}

/// Record a delete that just happened.
///
/// The audit row holds the state the row had and no "after".
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) when the delete happened outside an
/// audit scope, when no parked before-state is found because the
/// delete did not go through [`before_delete`], and with the
/// database's own errors from writing the audit row.
pub async fn after_delete<E, C>(am: E::ActiveModel, db: &C) -> Result<E::ActiveModel, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    if is_suspended() {
        return Ok(am);
    }
    if !E::audited_actions().contains(&AuditAction::Delete) {
        return Ok(am);
    }

    let key = StashKey::for_active_model::<E>(&am)?;
    let stashed = with_context(|ctx| ctx.stash_take(&key))?;

    let (id, mut snapshot) = match stashed {
        Some(Stashed::Present { id, snapshot }) => (id, snapshot),
        Some(Stashed::Missing) => {
            // The row was already gone: the delete changed nothing, so there is
            // nothing to audit.
            tracing::warn!(
                table = E::default().table_name(),
                "seaorm-auto-audit: delete matched no row, no audit row written"
            );
            return Ok(am);
        }
        None => {
            return Err(DbErr::Custom(format!(
                "seaorm-auto-audit: no before-state for `{}` — the delete did not go through \
                 `seaorm_auto_audit::before_delete`",
                E::default().table_name()
            )));
        }
    };

    // The action already says the row was removed; redacted or treated columns
    // are transformed or dropped the same as on create.
    redact::prepare_snapshot(
        &mut snapshot,
        E::redacted_columns(),
        E::excluded_columns(),
        E::modified_columns(),
    );

    let record = build_record(
        E::default().table_name(),
        id,
        AuditAction::Delete,
        Some(snapshot),
        None,
    )?;
    write_record(db, record).await?;

    Ok(am)
}

/// Build a record from the ambient scope: the actor and the request details.
///
/// Fails when there is no scope, before the caller touches the database.
pub(crate) fn build_record(
    table: &str,
    id: AuditId,
    action: AuditAction,
    before: Option<Json>,
    after: Option<Json>,
) -> Result<AuditRecord, DbErr> {
    let (updated_by_id, request) = with_context(|ctx| (ctx.user_id(), ctx.request().cloned()))?;

    Ok(AuditRecord {
        auditable_table: table.to_owned(),
        auditable_id: id,
        action,
        before_content: before,
        after_content: after,
        updated_by_id,
        ip_address: None,
        url: None,
        user_agent: None,
        comment: current_comment(),
    }
    .with_request_metadata(request.as_ref()))
}

/// Write one audit row.
///
/// The row goes through the same connection handle as the write it describes,
/// so an audited write inside a transaction commits the write and its audit
/// row together, or neither.
///
/// This is also the entry point for writes that bypass the hooks on purpose —
/// a bulk update that needs its own audit row, for instance. See the coverage
/// note in the README.
///
/// The record is stored as given. Redaction is the caller's on this path:
/// the function has no entity to ask which columns are redacted, so a
/// caller building content from a row applies [`crate::redact`] first, as
/// the hooks and the bulk wrappers do.
///
/// # Errors
///
/// Only the database's errors. There is deliberately no scope check
/// and no redaction on this path; see above.
pub async fn write_record<C>(db: &C, record: AuditRecord) -> Result<(), DbErr>
where
    C: ConnectionTrait,
{
    // No `RETURNING`: the inserted row is not needed, and asking for it would
    // cost a round trip on every audited write.
    audits::Entity::insert(audit_row(&record))
        .exec_without_returning(db)
        .await?;

    Ok(())
}

/// Write a batch of audit rows in one statement.
///
/// The bulk wrappers use this: a batch touching N rows costs one audit
/// statement instead of N round trips. An empty batch writes nothing. The
/// rows go through the same connection handle as the writes they describe,
/// exactly as with [`write_record`].
///
/// # Errors
///
/// Only the database's errors, as with [`write_record`]. An empty
/// batch is not an error.
pub async fn write_records<C>(db: &C, records: &[AuditRecord]) -> Result<(), DbErr>
where
    C: ConnectionTrait,
{
    if records.is_empty() {
        return Ok(());
    }

    for records in records.chunks(crate::STATEMENT_CHUNK) {
        let rows = records.iter().map(audit_row).collect::<Vec<_>>();
        audits::Entity::insert_many(rows)
            .exec_without_returning(db)
            .await?;
    }

    Ok(())
}

/// Record that one row was read.
///
/// SeaORM has no read hooks, so a read is recorded only when the application
/// marks it: call this after fetching a row whose access belongs in the
/// trail (opening a record to view it is the typical case). The record is
/// an event, not a state: it stores the action, the row, the actor and the
/// request, with no before snapshot of the row itself. What the read exposed is
/// a separate, caller-chosen payload; see `fetched` below.
///
/// `comment` says why the read happened, in the caller's words; it is what
/// tells a deliberate viewing apart from a row surfacing in search results.
/// An explicit comment wins; when no explicit comment is given, the ambient
/// [`scope_comment`](crate::scope_comment) value is used, if one is in scope.
/// `fetched` optionally records what the read exposed: a JSON object whose
/// keys name the columns, stored as the record's after content. The values
/// are the caller's choice (the observed values, or `null` for
/// columns-only). Keys named by the entity's
/// [`redacted_columns`](Auditable::redacted_columns) or
/// [`excluded_columns`](Auditable::excluded_columns) are stripped before
/// storing, so this path cannot carry credential material or excluded
/// columns into the trail either.
///
/// A scope is required, as for any audit row, and the call fails outside
/// one rather than writing an unattributed record.
///
/// # Errors
///
/// Returns an error when there is no audit scope, when the model's audit
/// id cannot be taken, or when the database does.
pub async fn record_read<E, C>(
    db: &C,
    model: &E::Model,
    comment: Option<&str>,
    fetched: Option<Json>,
) -> Result<(), DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    record_reads::<E, C>(db, std::slice::from_ref(model), comment, fetched).await
}

/// Record that rows were read, in one audit statement.
///
/// The batch form of [`record_read`], for a set of rows exposed together:
/// the page of search results actually displayed, not every row the search
/// matched. `comment` and `fetched` are stored on every record in the
/// batch, so a batch `fetched` should name columns with `null` values;
/// per-row values belong to single [`record_read`] calls. An explicit
/// comment wins; when no explicit comment is given, the ambient
/// [`scope_comment`](crate::scope_comment) value is used, if one is in scope.
///
/// # Errors
///
/// Returns an error when there is no audit scope, when a model's audit id
/// cannot be taken, or when the database does.
pub async fn record_reads<E, C>(
    db: &C,
    models: &[E::Model],
    comment: Option<&str>,
    fetched: Option<Json>,
) -> Result<(), DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    // Checked up front, not per record: a batch of zero still fails outside
    // a scope, so a missing scope is never mistaken for an empty page.
    with_context(|_| ())?;

    // The stripping below works by key, so a payload that is not an
    // object would sail through unstripped. Refuse it instead.
    if let Some(payload) = &fetched
        && !payload.is_object()
    {
        return Err(DbErr::Custom(
            "seaorm-auto-audit: `fetched` must be a JSON object whose keys name \
             the columns the read exposed"
                .to_owned(),
        ));
    }

    let fetched = fetched.map(|mut payload| {
        redact::drop_columns(&mut payload, E::redacted_columns());
        redact::drop_columns(&mut payload, E::excluded_columns());
        payload
    });

    let mut records = Vec::with_capacity(models.len());
    for model in models {
        records.push(build_read_record::<E>(model, fetched.clone(), comment)?);
    }
    write_records(db, &records).await
}

/// Run a select and record one read per returned model.
///
/// The select is run against `db` and the returned models are passed back,
/// so this replaces a plain `.all(db)` at the call site. Each audit row
/// stores that model's own JSON as its after content, produced through the
/// same entity snapshot path [`record_write`] uses, with the entity's
/// [`Auditable::redacted_columns`] and [`Auditable::excluded_columns`]
/// stripped exactly as [`record_reads`] strips them.
///
/// A scope is required. The check happens before the select runs, so a
/// select that returns no models still fails outside a scope and returns an
/// empty vector (writing nothing) inside one. An explicit comment wins; when
/// no explicit comment is given, the ambient [`crate::scope_comment`] value
/// is used, if one is in scope.
///
/// There is no paginator variant. SeaORM paginators fetch per page with their
/// own calls; a caller records each page by running `record_select` on the
/// page's select or [`record_reads`] on the fetched models.
///
/// # Errors
///
/// Returns an error when there is no audit scope, when the select fails, when
/// a model's snapshot or audit id cannot be built, or when the database does.
pub async fn record_select<E, C>(
    db: &C,
    select: Select<E>,
    comment: Option<&str>,
) -> Result<Vec<E::Model>, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    // Checked up front: a select that returns no models still fails outside
    // a scope, the same as `record_reads` does for an empty batch.
    with_context(|_| ())?;

    let models = select.all(db).await?;

    let mut records = Vec::with_capacity(models.len());
    for model in &models {
        let mut payload = to_json::<E>(model)?;
        redact::drop_columns(&mut payload, E::redacted_columns());
        redact::drop_columns(&mut payload, E::excluded_columns());
        records.push(build_read_record::<E>(model, Some(payload), comment)?);
    }
    // One chunked batch pass, not one insert per model. An empty batch writes
    // nothing.
    write_records(db, &records).await?;

    Ok(models)
}

fn build_read_record<E>(
    model: &E::Model,
    after: Option<Json>,
    comment: Option<&str>,
) -> Result<AuditRecord, DbErr>
where
    E: Auditable,
{
    let mut record = build_record(
        E::default().table_name(),
        E::audit_id(model)?,
        AuditAction::Read,
        None,
        after,
    )?;
    if let Some(comment) = comment {
        record.comment = Some(comment.to_owned());
    }
    Ok(record)
}

/// Record a manual write (create, update, or delete) for an entity through the
/// same snapshot pipeline the hooks use.
///
/// The snapshots are built via the entity's redaction/exclusion/treatment rules
/// (same as hook paths). `before` must be `None` for `Create`/`Delete` and
/// `Some(..)` for `Update`. `AuditAction::Read` is rejected; use
/// [`record_read`] or [`record_reads`] for reads. A scope is required. The
/// explicit `comment` parameter wins; if `None`, the current [`crate::scope_comment`]
/// applies.
pub async fn record_write<E, C>(
    db: &C,
    action: AuditAction,
    model: &E::Model,
    before: Option<&E::Model>,
    comment: Option<&str>,
) -> Result<(), DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    with_context(|_| ())?;

    match action {
        AuditAction::Read => {
            return Err(DbErr::Custom(
                "seaorm-auto-audit: use `record_read`/`record_reads` for read audits".to_owned(),
            ));
        }
        AuditAction::Create | AuditAction::Update | AuditAction::Delete => {}
    }
    match (action, before.is_some()) {
        (AuditAction::Update, false) => {
            return Err(DbErr::Custom(
                "seaorm-auto-audit: `record_write` Update requires `before: Some(..)`".to_owned(),
            ));
        }
        (AuditAction::Create, true) => {
            return Err(DbErr::Custom(
                "seaorm-auto-audit: `record_write` Create requires `before: None`".to_owned(),
            ));
        }
        (AuditAction::Delete, true) => {
            return Err(DbErr::Custom(
                "seaorm-auto-audit: `record_write` Delete requires `before: None`".to_owned(),
            ));
        }
        _ => {}
    }

    let (before_json, after_json) = match action {
        AuditAction::Create => {
            let mut after = to_json::<E>(model)?;
            redact::prepare_snapshot(
                &mut after,
                E::redacted_columns(),
                E::excluded_columns(),
                E::modified_columns(),
            );
            (None, Some(after))
        }
        AuditAction::Delete => {
            let mut before_snap = to_json::<E>(model)?;
            redact::prepare_snapshot(
                &mut before_snap,
                E::redacted_columns(),
                E::excluded_columns(),
                E::modified_columns(),
            );
            (Some(before_snap), None)
        }
        AuditAction::Update => {
            let before_model = before.expect("checked above");
            let mut before_snap = to_json::<E>(before_model)?;
            let mut after_snap = to_json::<E>(model)?;
            redact::prepare_update(
                &mut before_snap,
                &mut after_snap,
                E::redacted_columns(),
                E::excluded_columns(),
                E::modified_columns(),
            );
            (Some(before_snap), Some(after_snap))
        }
        AuditAction::Read => unreachable!(),
    };

    let mut record = build_record(
        E::default().table_name(),
        E::audit_id(model)?,
        action,
        before_json,
        after_json,
    )?;
    if let Some(c) = comment {
        record.comment = Some(c.to_owned());
    }
    write_record(db, record).await
}

/// The `audits` row of one record.
fn audit_row(record: &AuditRecord) -> audits::ActiveModel {
    audits::ActiveModel {
        id: Set(uuid::Uuid::now_v7()),
        created_at: Set(chrono::Utc::now().fixed_offset()),
        auditable_table: Set(record.auditable_table.clone()),
        auditable_id: Set(record.auditable_id.clone().into_string()),
        action: Set(record.action.as_str().to_owned()),
        before_content: Set(record.before_content.clone()),
        after_content: Set(record.after_content.clone()),
        updated_by_id: Set(record.updated_by_id.clone().map(AuditId::into_string)),
        ip_address: Set(record.ip_address.clone()),
        url: Set(record.url.clone()),
        user_agent: Set(record.user_agent.clone()),
        comment: Set(record.comment.clone()),
    }
}

/// Read the current row of an active model.
async fn fetch_row<E, C>(am: &E::ActiveModel, db: &C) -> Result<Option<E::Model>, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    let mut condition = Condition::all();
    for primary_key in <E::PrimaryKey as Iterable>::iter() {
        let column = primary_key.into_column();
        let value = am.get(column).into_value().ok_or_else(|| {
            DbErr::Custom(format!(
                "seaorm-auto-audit: `{}` was written without a primary key",
                E::default().table_name()
            ))
        })?;
        condition = condition.add(column.eq(value));
    }

    E::find().filter(condition).one(db).await
}

/// Wire SeaORM's lifecycle hooks to the helper.
///
/// ```ignore
/// // in the entity module, replacing `impl ActiveModelBehavior for ActiveModel {}`
/// seaorm_auto_audit::impl_audit_hooks!(users::Entity, users::ActiveModel);
/// ```
///
/// # Options
///
/// Options may follow the two type arguments, each at most once, in any order.
/// Each value is a closure or a path to an async function. The generated hooks
/// run the standard audit logic first, then the caller's function, inside the
/// same transaction as the write. An error from the caller's function rolls the
/// write and its audit row back together, so these are extensions of the audited
/// write, not fire-and-forget side effects.
///
/// ```ignore
/// seaorm_auto_audit::impl_audit_hooks!(Post::Entity, Post::ActiveModel,
///     after_create: |model, db| async move {
///         // runs after the create audit row is written
///         Ok(())
///     },
///     after_update: |model, db| async move { Ok(()) },
///     after_delete: |am, db| async move { Ok(()) },
///     before_update: |am, db| async move {
///         // may modify `am`; the returned model is saved and audited
///         Ok(am)
///     },
/// );
/// ```
///
/// - `after_create`: runs in `after_save` for an insert, after the standard
///   audit logic. Signature: `Fn(&Model, &C) -> Future<Output = Result<(), DbErr>>`.
/// - `after_update`: runs in `after_save` for an update, after the standard
///   audit logic. Same signature as `after_create`.
/// - `after_delete`: runs in `after_delete`, after the standard audit logic.
///   Signature: `Fn(&ActiveModel, &C) -> Future<Output = Result<(), DbErr>>`.
/// - `before_update`: runs in `before_save` for an update (never for an
///   insert), after the standard `before_save` logic (so the before-state stash
///   is already taken). Signature:
///   `Fn(ActiveModel, &C) -> Future<Output = Result<ActiveModel, DbErr>>`; the
///   returned active model is the one that gets saved.
#[macro_export]
macro_rules! impl_audit_hooks {
    // No options: keep expanding exactly as before.
    ($entity:ty, $active_model:ty) => {
        #[$crate::async_trait::async_trait]
        impl sea_orm::ActiveModelBehavior for $active_model {
            async fn before_save<C>(self, db: &C, insert: bool) -> Result<Self, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                $crate::before_save::<$entity, _>(self, db, insert).await
            }

            async fn after_save<C>(
                model: <Self::Entity as sea_orm::EntityTrait>::Model,
                db: &C,
                insert: bool,
            ) -> Result<<Self::Entity as sea_orm::EntityTrait>::Model, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                $crate::after_save::<$entity, _>(model, db, insert).await
            }

            async fn before_delete<C>(self, db: &C) -> Result<Self, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                $crate::before_delete::<$entity, _>(self, db).await
            }

            async fn after_delete<C>(self, db: &C) -> Result<Self, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                $crate::after_delete::<$entity, _>(self, db).await
            }
        }
    };

    // Options form: delegate to the parser.
    ($entity:ty, $active_model:ty, $($rest:tt)+) => {
        $crate::impl_audit_hooks!(
            @parse $entity, $active_model,
            before_update = [],
            after_create = [],
            after_update = [],
            after_delete = [];
            $($rest)+
        );
    };

    (@parse $entity:ty, $active_model:ty,
        before_update = [],
        after_create = [$($ac:tt)*],
        after_update = [$($au:tt)*],
        after_delete = [$($ad:tt)*];
        before_update : $handler:expr $(, $($rest:tt)*)?
    ) => {
        $crate::impl_audit_hooks!(
            @parse $entity, $active_model,
            before_update = [$handler],
            after_create = [$($ac)*],
            after_update = [$($au)*],
            after_delete = [$($ad)*];
            $($($rest)*)?
        );
    };

    (@parse $entity:ty, $active_model:ty,
        before_update = [$($bu:tt)*],
        after_create = [],
        after_update = [$($au:tt)*],
        after_delete = [$($ad:tt)*];
        after_create : $handler:expr $(, $($rest:tt)*)?
    ) => {
        $crate::impl_audit_hooks!(
            @parse $entity, $active_model,
            before_update = [$($bu)*],
            after_create = [$handler],
            after_update = [$($au)*],
            after_delete = [$($ad)*];
            $($($rest)*)?
        );
    };

    (@parse $entity:ty, $active_model:ty,
        before_update = [$($bu:tt)*],
        after_create = [$($ac:tt)*],
        after_update = [],
        after_delete = [$($ad:tt)*];
        after_update : $handler:expr $(, $($rest:tt)*)?
    ) => {
        $crate::impl_audit_hooks!(
            @parse $entity, $active_model,
            before_update = [$($bu)*],
            after_create = [$($ac)*],
            after_update = [$handler],
            after_delete = [$($ad)*];
            $($($rest)*)?
        );
    };

    (@parse $entity:ty, $active_model:ty,
        before_update = [$($bu:tt)*],
        after_create = [$($ac:tt)*],
        after_update = [$($au:tt)*],
        after_delete = [];
        after_delete : $handler:expr $(, $($rest:tt)*)?
    ) => {
        $crate::impl_audit_hooks!(
            @parse $entity, $active_model,
            before_update = [$($bu)*],
            after_create = [$($ac)*],
            after_update = [$($au)*],
            after_delete = [$handler];
            $($($rest)*)?
        );
    };

    // All options parsed (slots are empty or filled).
    (@parse $entity:ty, $active_model:ty,
        before_update = [$($bu:tt)*],
        after_create = [$($ac:tt)*],
        after_update = [$($au:tt)*],
        after_delete = [$($ad:tt)*];
        $(,)?
    ) => {
        $crate::impl_audit_hooks!(
            @emit $entity, $active_model,
            before_update = [$($bu)*],
            after_create = [$($ac)*],
            after_update = [$($au)*],
            after_delete = [$($ad)*];
        );
    };

    (@emit $entity:ty, $active_model:ty,
        before_update = [$($bu:tt)*],
        after_create = [$($ac:tt)*],
        after_update = [$($au:tt)*],
        after_delete = [$($ad:tt)*];
    ) => {
        #[$crate::async_trait::async_trait]
        impl sea_orm::ActiveModelBehavior for $active_model {
            async fn before_save<C>(self, db: &C, insert: bool) -> Result<Self, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                let am = $crate::before_save::<$entity, _>(self, db, insert).await?;
                $crate::impl_audit_hooks!(@opt_before_update am, db, insert; $($bu)*)
            }

            async fn after_save<C>(
                model: <Self::Entity as sea_orm::EntityTrait>::Model,
                db: &C,
                insert: bool,
            ) -> Result<<Self::Entity as sea_orm::EntityTrait>::Model, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                let model = $crate::after_save::<$entity, _>(model, db, insert).await?;
                if insert {
                    $crate::impl_audit_hooks!(@opt_after_create model, db; $($ac)*);
                } else {
                    $crate::impl_audit_hooks!(@opt_after_update model, db; $($au)*);
                }
                Ok(model)
            }

            async fn before_delete<C>(self, db: &C) -> Result<Self, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                $crate::before_delete::<$entity, _>(self, db).await
            }

            async fn after_delete<C>(self, db: &C) -> Result<Self, sea_orm::DbErr>
            where
                C: sea_orm::ConnectionTrait,
            {
                let am = $crate::after_delete::<$entity, _>(self, db).await?;
                $crate::impl_audit_hooks!(@opt_after_delete am, db; $($ad)*)
            }
        }
    };

    (@opt_before_update $am:ident, $db:ident, $insert:ident; $handler:expr) => {
        if $insert {
            Ok($am)
        } else {
            fn __call<'a, F, Fut, A, C>(f: F, am: A, db: &'a C) -> Fut
            where
                F: FnOnce(A, &'a C) -> Fut,
                Fut: ::core::future::Future<Output = Result<A, sea_orm::DbErr>> + 'a,
                C: sea_orm::ConnectionTrait,
            {
                f(am, db)
            }
            __call($handler, $am, $db).await
        }
    };
    (@opt_before_update $am:ident, $db:ident, $insert:ident;) => {
        Ok($am)
    };

    (@opt_after_create $model:ident, $db:ident; $handler:expr) => {
        {
            fn __call<'a, F, Fut, M, C>(f: F, model: &'a M, db: &'a C) -> Fut
            where
                F: FnOnce(&'a M, &'a C) -> Fut,
                Fut: ::core::future::Future<Output = Result<(), sea_orm::DbErr>> + 'a,
                C: sea_orm::ConnectionTrait,
            {
                f(model, db)
            }
            __call($handler, &$model, $db).await?;
        }
    };
    (@opt_after_create $model:ident, $db:ident;) => {};

    (@opt_after_update $model:ident, $db:ident; $handler:expr) => {
        {
            fn __call<'a, F, Fut, M, C>(f: F, model: &'a M, db: &'a C) -> Fut
            where
                F: FnOnce(&'a M, &'a C) -> Fut,
                Fut: ::core::future::Future<Output = Result<(), sea_orm::DbErr>> + 'a,
                C: sea_orm::ConnectionTrait,
            {
                f(model, db)
            }
            __call($handler, &$model, $db).await?;
        }
    };
    (@opt_after_update $model:ident, $db:ident;) => {};

    (@opt_after_delete $am:ident, $db:ident; $handler:expr) => {{
        fn __call<'a, F, Fut, A, C>(f: F, am: &'a A, db: &'a C) -> Fut
        where
            F: FnOnce(&'a A, &'a C) -> Fut,
            Fut: ::core::future::Future<Output = Result<(), sea_orm::DbErr>> + 'a,
            C: sea_orm::ConnectionTrait,
        {
            f(am, db)
        }
        __call($handler, &$am, $db).await?;
        Ok($am)
    }};
    (@opt_after_delete $am:ident, $db:ident;) => {
        Ok($am)
    };
}

//! Audited wrappers for the bulk write methods.
//!
//! SeaORM's lifecycle hooks fire only from `ActiveModel`'s own methods, so
//! `Entity::insert_many`, `Entity::update_many`, `Entity::delete_many` and
//! `Entity::delete_by_id` leave no audit trail on their own. These wrappers
//! are the sanctioned way to use them on an audited table. The same applies to
//! bulk upserts and saves, which [`audited_upsert`] and [`audited_save_many`]
//! cover:
//!
//! ```ignore
//! let txn = db.begin().await?;
//! seaorm_auto_audit::insert_many::<users::Entity, _, _>(&txn, models).await?;
//! seaorm_auto_audit::update_many::<users::Entity, _>(&txn, filter, values).await?;
//! seaorm_auto_audit::delete_many::<users::Entity, _>(&txn, filter).await?;
//! seaorm_auto_audit::delete_by_id::<users::Entity, _, _>(&txn, id).await?;
//! txn.commit().await?;
//! ```
//!
//! Each wrapper reads the affected rows as the before state, runs the write on
//! the same connection handle, reads the after state where the write has one,
//! and writes one audit row per affected row, batched into a single statement
//! through [`write_records`]. The redaction rules are the same as the hook
//! path's.
//!
//! Run them inside the caller's transaction: that is what makes the writes and
//! their audit rows commit or roll back together.
//!
//! The wrappers forbid nothing. The coverage checker still bans the raw calls
//! in application code (`seaorm-auto-audit-check`); these are the replacement.
//!
//! [`write_records`]: crate::write_records

use std::collections::HashMap;

use sea_orm::sea_query::{IntoValueTuple, OnConflict};
use sea_orm::{
    ActiveModelTrait, ActiveValue, ColumnTrait, Condition, ConnectionTrait, DbBackend, DbErr,
    DeleteResult, EntityTrait, Iden, IntoActiveModel, Iterable, ModelTrait, PrimaryKeyToColumn,
    PrimaryKeyTrait, QueryFilter, UpdateResult, Value,
};

use crate::auditable::Auditable;
use crate::context::{is_suspended, with_context};
use crate::hooks::{build_record, write_records};
use crate::id::AuditId;
use crate::record::AuditAction;
use crate::redact;
use crate::stash::to_json;

/// Insert many rows and write one `create` audit row for each.
///
/// The rows are read back after the insert, so the audit row holds what the
/// database actually stored. Backends with `RETURNING` (Postgres, SQLite) get
/// the rows in the insert statement; MySQL does not support that, so every
/// model must carry an explicit primary key and the rows are selected back by
/// it.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) outside an audit scope (unless
/// suspended). On MySQL, fails when any model lacks an explicit
/// primary key. Also fails when
/// [`Auditable::audit_id`] rejects a
/// row, and with the database's own errors.
pub async fn insert_many<E, C, I>(db: &C, models: I) -> Result<Vec<E::Model>, DbErr>
where
    E: Auditable,
    E::Model: IntoActiveModel<E::ActiveModel>,
    C: ConnectionTrait,
    I: IntoIterator<Item = E::ActiveModel>,
{
    let models: Vec<E::ActiveModel> = models.into_iter().collect();
    if models.is_empty() {
        return Ok(Vec::new());
    }

    let audited = !is_suspended() && E::audited_actions().contains(&AuditAction::Create);
    if audited {
        with_context(|_| ())?;
    }
    let keys = explicit_keys::<E>(&models)?;

    // The insert goes in slices: one statement binds a variable per
    // column per row, and past a few thousand wide rows that exceeds the
    // backends' per-statement variable limits ("too many SQL variables").
    let mut inserted = Vec::with_capacity(models.len());
    if db.get_database_backend() == DbBackend::MySql {
        let Some(keys) = keys else {
            return Err(DbErr::Custom(format!(
                "seaorm-auto-audit: MySQL cannot generate primary keys for `{}` inside \
                 `insert_many` — set the primary key on every model, or insert them one at a \
                 time inside an audit scope",
                E::default().table_name()
            )));
        };
        for (models, keys) in models
            .chunks(crate::STATEMENT_CHUNK)
            .zip(keys.chunks(crate::STATEMENT_CHUNK))
        {
            E::insert_many(models.to_vec()).exec(db).await?;
            inserted.extend(select_by_key_values::<E, C>(db, keys).await?);
        }
    } else {
        for models in models.chunks(crate::STATEMENT_CHUNK) {
            inserted.extend(
                E::insert_many(models.to_vec())
                    .exec_with_returning(db)
                    .await?,
            );
        }
    }

    if !audited {
        return Ok(inserted);
    }

    let mut records = Vec::with_capacity(inserted.len());
    for model in &inserted {
        let mut after = to_json::<E>(model)?;
        redact::prepare_snapshot(
            &mut after,
            E::redacted_columns(),
            E::excluded_columns(),
            E::modified_columns(),
        );
        records.push(build_record(
            E::default().table_name(),
            E::audit_id(model)?,
            AuditAction::Create,
            None,
            Some(after),
        )?);
    }
    write_records(db, &records).await?;

    Ok(inserted)
}

/// Update every row matching `filter` and audit each one.
///
/// `values` is the `SET` half of the update, the same `ActiveModel` that
/// `Entity::update_many().set(..)` takes. The before state is every row the
/// filter matches; the after state is read back by primary key, so a row that
/// no longer matches the filter is still audited.
///
/// The primary key itself cannot be changed this way: the trail is keyed by
/// the row's existing key, so a `values` model that sets a primary key column
/// is rejected before anything runs.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) outside an audit scope (unless
/// suspended), when `values` sets a primary key column, when
/// [`Auditable::audit_id`] rejects a
/// row, and with the database's own errors.
pub async fn update_many<E, C>(
    db: &C,
    filter: Condition,
    values: E::ActiveModel,
) -> Result<UpdateResult, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    let audited = !is_suspended() && E::audited_actions().contains(&AuditAction::Update);
    if audited {
        with_context(|_| ())?;
    }

    // The read-back below finds the after state under the rows' existing
    // keys. A `values` model that sets a key column would move a row to a
    // new key, the read-back would miss it, and the row would be recorded
    // as deleted when it is alive under the new key. Refuse up front.
    for primary_key in <E::PrimaryKey as Iterable>::iter() {
        if matches!(values.get(primary_key.into_column()), ActiveValue::Set(_)) {
            return Err(DbErr::Custom(format!(
                "seaorm-auto-audit: `update_many` on `{}` cannot change the primary key — \
                 update the row with `am.update(db)` inside a scope instead",
                E::default().table_name()
            )));
        }
    }

    let before_models = if audited {
        E::find().filter(filter.clone()).all(db).await?
    } else {
        Vec::new()
    };
    let result = E::update_many().set(values).filter(filter).exec(db).await?;

    if !audited {
        return Ok(result);
    }

    if before_models.is_empty() {
        return Ok(result);
    }

    let mut after_by_id: HashMap<AuditId, E::Model> =
        select_by_primary_keys::<E, C>(db, &before_models)
            .await?
            .into_iter()
            .map(|model| Ok((E::audit_id(&model)?, model)))
            .collect::<Result<_, DbErr>>()?;

    let mut records = Vec::with_capacity(before_models.len());
    for before_model in &before_models {
        let id = E::audit_id(before_model)?;
        let mut before = to_json::<E>(before_model)?;

        match after_by_id.remove(&id) {
            Some(after_model) => {
                let mut after = to_json::<E>(&after_model)?;
                redact::prepare_update(
                    &mut before,
                    &mut after,
                    E::redacted_columns(),
                    E::excluded_columns(),
                    E::modified_columns(),
                );
                // A row the update left exactly as it was changed nothing:
                // no audit row for it, though other rows may have changed.
                if !redact::holds_no_change(&before, &after) {
                    records.push(build_record(
                        E::default().table_name(),
                        id,
                        AuditAction::Update,
                        Some(before),
                        Some(after),
                    )?);
                }
            }
            None => {
                // The row stopped existing as part of the update (a trigger,
                // or a delete racing the update). Record what was there.
                redact::prepare_snapshot(
                    &mut before,
                    E::redacted_columns(),
                    E::excluded_columns(),
                    E::modified_columns(),
                );
                records.push(build_record(
                    E::default().table_name(),
                    id,
                    AuditAction::Delete,
                    Some(before),
                    None,
                )?);
            }
        }
    }
    write_records(db, &records).await?;

    Ok(result)
}

/// Delete every row matching `filter` and audit each one.
///
/// The matching rows are read first, inside the caller's transaction,
/// and each becomes one `delete` audit row holding the row's full
/// before state. A filter that matches nothing deletes nothing,
/// writes no audit rows, and succeeds.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) outside an audit scope (unless
/// suspended), when
/// [`Auditable::audit_id`] rejects a
/// row, and with the database's own errors.
pub async fn delete_many<E, C>(db: &C, filter: Condition) -> Result<DeleteResult, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
{
    let audited = !is_suspended() && E::audited_actions().contains(&AuditAction::Delete);
    if audited {
        with_context(|_| ())?;
    }

    let before_models = if audited {
        E::find().filter(filter.clone()).all(db).await?
    } else {
        Vec::new()
    };
    let result = E::delete_many().filter(filter).exec(db).await?;

    if !audited {
        return Ok(result);
    }

    let mut records = Vec::with_capacity(before_models.len());
    for model in &before_models {
        let mut before = to_json::<E>(model)?;
        redact::prepare_snapshot(
            &mut before,
            E::redacted_columns(),
            E::excluded_columns(),
            E::modified_columns(),
        );
        records.push(build_record(
            E::default().table_name(),
            E::audit_id(model)?,
            AuditAction::Delete,
            Some(before),
            None,
        )?);
    }
    write_records(db, &records).await?;

    Ok(result)
}

/// Delete one row by primary key and audit it.
///
/// Takes the same argument as `Entity::delete_by_id`: the primary key value,
/// or a tuple for a composite key.
///
/// # Errors
///
/// As [`delete_many`], and when the key value carries more values
/// than the entity has key columns.
pub async fn delete_by_id<E, C, T>(db: &C, id: T) -> Result<DeleteResult, DbErr>
where
    E: Auditable,
    C: ConnectionTrait,
    T: Into<<E::PrimaryKey as PrimaryKeyTrait>::ValueType>,
{
    let filter = primary_key_condition::<E>(id.into())?;
    delete_many::<E, C>(db, filter).await
}

/// A condition matching the primary key carried by `value`.
fn primary_key_condition<E>(
    value: <E::PrimaryKey as PrimaryKeyTrait>::ValueType,
) -> Result<Condition, DbErr>
where
    E: EntityTrait,
{
    let mut condition = Condition::all();
    let mut keys = <E::PrimaryKey as Iterable>::iter();

    for value in value.into_value_tuple() {
        let key = keys.next().ok_or_else(|| {
            DbErr::Custom(format!(
                "seaorm-auto-audit: `{}` got more primary-key values than key columns",
                E::default().table_name()
            ))
        })?;
        condition = condition.add(key.into_column().eq(value));
    }

    Ok(condition)
}

/// The primary key values of every model, or `None` when any model leaves a
/// key to the database.
fn explicit_keys<E>(models: &[E::ActiveModel]) -> Result<Option<Vec<Vec<Value>>>, DbErr>
where
    E: EntityTrait,
{
    let mut keys = Vec::with_capacity(models.len());
    for am in models {
        let mut row = Vec::new();
        for primary_key in <E::PrimaryKey as Iterable>::iter() {
            match am.get(primary_key.into_column()).into_value() {
                Some(value) => row.push(value),
                None => return Ok(None),
            }
        }
        keys.push(row);
    }
    Ok(Some(keys))
}

/// The rows with the given primary key values.
///
/// The read-back condition is an `OR` of one `AND` per row, so its
/// expression tree grows with the row count, and SQLite refuses an
/// expression tree deeper than 1000: a bulk operation over more rows
/// than that failed there with "Expression tree is too large". The
/// read-backs below go in slices of `STATEMENT_CHUNK` keys.
async fn select_by_key_values<E, C>(db: &C, keys: &[Vec<Value>]) -> Result<Vec<E::Model>, DbErr>
where
    E: EntityTrait,
    C: ConnectionTrait,
{
    let mut rows = Vec::new();
    for keys in keys.chunks(crate::STATEMENT_CHUNK) {
        let mut condition = Condition::any();
        for values in keys {
            let mut row = Condition::all();
            for (primary_key, value) in <E::PrimaryKey as Iterable>::iter().zip(values.iter()) {
                row = row.add(primary_key.into_column().eq(value.clone()));
            }
            condition = condition.add(row);
        }
        rows.extend(E::find().filter(condition).all(db).await?);
    }

    Ok(rows)
}

/// The rows of `models`, read back by primary key.
async fn select_by_primary_keys<E, C>(db: &C, models: &[E::Model]) -> Result<Vec<E::Model>, DbErr>
where
    E: EntityTrait,
    C: ConnectionTrait,
{
    if models.is_empty() {
        return Ok(Vec::new());
    }

    // `OR` of one `AND` per row, in slices of STATEMENT_CHUNK keys. Never let a
    // slice collapse to a bare `Condition::any()` with no clauses: that
    // would select the whole table.
    let mut rows = Vec::new();
    for models in models.chunks(crate::STATEMENT_CHUNK) {
        let mut condition = Condition::any();
        for model in models {
            let mut row = Condition::all();
            for primary_key in <E::PrimaryKey as Iterable>::iter() {
                let column = primary_key.into_column();
                row = row.add(column.eq(model.get(column)));
            }
            condition = condition.add(row);
        }
        rows.extend(E::find().filter(condition).all(db).await?);
    }

    Ok(rows)
}

/// The `ON CONFLICT` clause for an upsert on `E`'s primary key: on a
/// conflicting key, every non-primary-key column is updated.
fn on_conflict_for<E: EntityTrait>() -> OnConflict {
    let pk: Vec<E::Column> = <E::PrimaryKey as Iterable>::iter()
        .map(|key| key.into_column())
        .collect();
    let pk_names: Vec<String> = pk.iter().map(Iden::to_string).collect();
    let update: Vec<E::Column> = E::Column::iter()
        .filter(|column| !pk_names.contains(&Iden::to_string(column)))
        .collect();
    let mut on_conflict = OnConflict::columns(pk);
    on_conflict.update_columns(update);
    on_conflict
}

/// Insert or update many rows and audit each one as the action it performed.
///
/// The write is a single `INSERT ... ON CONFLICT` per chunk, updating every
/// non-primary-key column when the primary key already exists. The audit
/// action is decided by reading the batch's keys before and after the write,
/// never from driver return values (affected-row counts mean different things
/// on MySQL and Postgres):
///
/// - a key absent before and present after is a `create`;
/// - a key present on both sides with changed values is an `update`,
///   snapshotted through the update preparation (changed columns only);
/// - a key present on both sides unchanged writes no audit row.
///
/// The after-read models for the batch's keys are returned, mirroring
/// [`insert_many`]'s return shape.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) outside an audit scope (unless
/// suspended), when [`Auditable::audit_id`] rejects a row, and with the
/// database's own errors.
pub async fn audited_upsert<E, C>(db: &C, models: Vec<E::Model>) -> Result<Vec<E::Model>, DbErr>
where
    E: Auditable,
    E::Model: IntoActiveModel<E::ActiveModel>,
    C: ConnectionTrait,
{
    if models.is_empty() {
        return Ok(Vec::new());
    }

    let audits_create = !is_suspended() && E::audited_actions().contains(&AuditAction::Create);
    let audits_update = !is_suspended() && E::audited_actions().contains(&AuditAction::Update);
    let audited = audits_create || audits_update;
    if audited {
        with_context(|_| ())?;
    }

    let before_by_id: HashMap<AuditId, E::Model> = if audited {
        select_by_primary_keys::<E, C>(db, &models)
            .await?
            .into_iter()
            .map(|model| Ok((E::audit_id(&model)?, model)))
            .collect::<Result<_, DbErr>>()?
    } else {
        HashMap::new()
    };

    let on_conflict = on_conflict_for::<E>();
    for chunk in models.chunks(crate::STATEMENT_CHUNK) {
        let active_models: Vec<E::ActiveModel> = chunk
            .iter()
            .cloned()
            .map(IntoActiveModel::into_active_model)
            .collect();
        E::insert_many(active_models)
            .on_conflict(on_conflict.clone())
            .exec(db)
            .await?;
    }

    let after_models = select_by_primary_keys::<E, C>(db, &models).await?;

    if !audited {
        return Ok(after_models);
    }

    let mut records = Vec::with_capacity(after_models.len());
    for after_model in &after_models {
        let id = E::audit_id(after_model)?;
        match before_by_id.get(&id) {
            None => {
                if !audits_create {
                    continue;
                }
                let mut after = to_json::<E>(after_model)?;
                redact::prepare_snapshot(
                    &mut after,
                    E::redacted_columns(),
                    E::excluded_columns(),
                    E::modified_columns(),
                );
                records.push(build_record(
                    E::default().table_name(),
                    id,
                    AuditAction::Create,
                    None,
                    Some(after),
                )?);
            }
            Some(before_model) => {
                if !audits_update {
                    continue;
                }
                let mut before = to_json::<E>(before_model)?;
                let mut after = to_json::<E>(after_model)?;
                redact::prepare_update(
                    &mut before,
                    &mut after,
                    E::redacted_columns(),
                    E::excluded_columns(),
                    E::modified_columns(),
                );
                if !redact::holds_no_change(&before, &after) {
                    records.push(build_record(
                        E::default().table_name(),
                        id,
                        AuditAction::Update,
                        Some(before),
                        Some(after),
                    )?);
                }
            }
        }
    }
    write_records(db, &records).await?;

    Ok(after_models)
}

/// Save many active models and audit each one as the action it performed.
///
/// Mirrors [`update_many`]'s shape for active models that may be inserts or
/// updates: an active model with an unset primary key is inserted; one with a
/// set primary key is written as an upsert on that key. The before-read covers
/// the set-key subset in one query. Classification is by reads, never by
/// driver return values: a key absent before and present after is a `create`
/// (including a set key that was not in the table), a key present on both
/// sides with changed values is an `update`, and an unchanged row writes no
/// audit row.
///
/// The after-read models for the batch's keys are returned.
///
/// # Errors
///
/// [`NO_SCOPE`](crate::NO_SCOPE) outside an audit scope (unless
/// suspended). On MySQL, fails when any unset-key model cannot be read back
/// because MySQL cannot generate primary keys for a bulk insert. Also fails
/// when [`Auditable::audit_id`] rejects a row, and with the database's own
/// errors.
pub async fn audited_save_many<E, C>(
    db: &C,
    active_models: Vec<E::ActiveModel>,
) -> Result<Vec<E::Model>, DbErr>
where
    E: Auditable,
    E::Model: IntoActiveModel<E::ActiveModel>,
    C: ConnectionTrait,
{
    if active_models.is_empty() {
        return Ok(Vec::new());
    }

    let audits_create = !is_suspended() && E::audited_actions().contains(&AuditAction::Create);
    let audits_update = !is_suspended() && E::audited_actions().contains(&AuditAction::Update);
    let audited = audits_create || audits_update;
    if audited {
        with_context(|_| ())?;
    }

    let mut insert_models: Vec<E::ActiveModel> = Vec::new();
    let mut upsert_models: Vec<E::ActiveModel> = Vec::new();
    let mut upsert_keys: Vec<Vec<Value>> = Vec::new();
    for active_model in active_models {
        match explicit_key_of::<E>(&active_model)? {
            Some(key) => {
                upsert_keys.push(key);
                upsert_models.push(active_model);
            }
            None => insert_models.push(active_model),
        }
    }

    let before_by_id: HashMap<AuditId, E::Model> = if audited && !upsert_keys.is_empty() {
        select_by_key_values::<E, C>(db, &upsert_keys)
            .await?
            .into_iter()
            .map(|model| Ok((E::audit_id(&model)?, model)))
            .collect::<Result<_, DbErr>>()?
    } else {
        HashMap::new()
    };

    let mut result: Vec<E::Model> = Vec::with_capacity(insert_models.len() + upsert_models.len());

    // Unset-key active models are plain inserts.
    if !insert_models.is_empty() {
        let keys = explicit_keys::<E>(&insert_models)?;
        let mut inserted: Vec<E::Model> = Vec::with_capacity(insert_models.len());
        if db.get_database_backend() == DbBackend::MySql {
            let Some(keys) = keys else {
                return Err(DbErr::Custom(format!(
                    "seaorm-auto-audit: MySQL cannot generate primary keys for `{}` inside \
                     `audited_save_many` — set the primary key on every model, or insert them \
                     one at a time inside an audit scope",
                    E::default().table_name()
                )));
            };
            for (chunk, key_chunk) in insert_models
                .chunks(crate::STATEMENT_CHUNK)
                .zip(keys.chunks(crate::STATEMENT_CHUNK))
            {
                E::insert_many(chunk.to_vec()).exec(db).await?;
                inserted.extend(select_by_key_values::<E, C>(db, key_chunk).await?);
            }
        } else {
            for chunk in insert_models.chunks(crate::STATEMENT_CHUNK) {
                inserted.extend(
                    E::insert_many(chunk.to_vec())
                        .exec_with_returning(db)
                        .await?,
                );
            }
        }
        result.extend(inserted);
    }

    // Set-key active models are upserts (a missing key becomes an insert).
    if !upsert_models.is_empty() {
        let on_conflict = on_conflict_for::<E>();
        for chunk in upsert_models.chunks(crate::STATEMENT_CHUNK) {
            E::insert_many(chunk.to_vec())
                .on_conflict(on_conflict.clone())
                .exec(db)
                .await?;
        }
        let after_upserts = select_by_key_values::<E, C>(db, &upsert_keys).await?;
        result.extend(after_upserts);
    }

    if !audited {
        return Ok(result);
    }

    let mut records: Vec<crate::record::AuditRecord> = Vec::new();
    for model in &result {
        let id = E::audit_id(model)?;
        match before_by_id.get(&id) {
            None => {
                if !audits_create {
                    continue;
                }
                let mut after = to_json::<E>(model)?;
                redact::prepare_snapshot(
                    &mut after,
                    E::redacted_columns(),
                    E::excluded_columns(),
                    E::modified_columns(),
                );
                records.push(build_record(
                    E::default().table_name(),
                    id,
                    AuditAction::Create,
                    None,
                    Some(after),
                )?);
            }
            Some(before_model) => {
                if !audits_update {
                    continue;
                }
                let mut before = to_json::<E>(before_model)?;
                let mut after = to_json::<E>(model)?;
                redact::prepare_update(
                    &mut before,
                    &mut after,
                    E::redacted_columns(),
                    E::excluded_columns(),
                    E::modified_columns(),
                );
                if !redact::holds_no_change(&before, &after) {
                    records.push(build_record(
                        E::default().table_name(),
                        id,
                        AuditAction::Update,
                        Some(before),
                        Some(after),
                    )?);
                }
            }
        }
    }
    write_records(db, &records).await?;

    Ok(result)
}

/// The primary key values of one active model, or `None` when any key column
/// is unset.
fn explicit_key_of<E>(am: &E::ActiveModel) -> Result<Option<Vec<Value>>, DbErr>
where
    E: EntityTrait,
{
    let mut row = Vec::new();
    for primary_key in <E::PrimaryKey as Iterable>::iter() {
        match am.get(primary_key.into_column()).into_value() {
            Some(value) => row.push(value),
            None => return Ok(None),
        }
    }
    Ok(Some(row))
}

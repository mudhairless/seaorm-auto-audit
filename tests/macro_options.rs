//! Integration tests for the `impl_audit_hooks!` options form.
//!
//! Uses a real SQLite database so ordering and transaction rollback can be
//! observed.

use std::sync::atomic::{AtomicUsize, Ordering};

use sea_orm::entity::prelude::*;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, Database, DatabaseConnection,
    EntityTrait, IntoActiveModel, QueryFilter, TransactionTrait,
};
use seaorm_auto_audit::{Audits, scope};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// The DDL of the audit table, the same file the crate ships.
const AUDITS_DDL: &str = include_str!("../sql/setup.sqlite.sql");

const POSTS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS posts (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL
);
"#;

const NOTES_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS notes (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL
);
"#;

const TASKS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS tasks (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL
);
"#;

const ITEMS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS items (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL
);
"#;

const COMBOS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS combos (
    id TEXT PRIMARY KEY,
    title TEXT NOT NULL,
    body TEXT NOT NULL
);
"#;

async fn apply(db: &DatabaseConnection, ddl: &str) {
    db.execute_unprepared(ddl)
        .await
        .expect("schema should apply");
}

async fn database() -> DatabaseConnection {
    let file = tempfile::Builder::new()
        .prefix("seaorm-auto-audit-macro-")
        .suffix(".sqlite")
        .tempfile()
        .expect("the temporary database should be creatable");
    let url = format!("sqlite://{}", file.path().display());
    // Keep the temp file alive for the lifetime of the process by leaking it.
    // Each test creates its own database.
    std::mem::forget(file);

    let mut options = sea_orm::ConnectOptions::new(url);
    options.max_connections(1);
    let db = Database::connect(options)
        .await
        .expect("the test database should be reachable");
    db.execute_unprepared("PRAGMA busy_timeout = 30000;")
        .await
        .expect("busy timeout should be set");
    apply(&db, AUDITS_DDL).await;
    apply(&db, POSTS_DDL).await;
    apply(&db, NOTES_DDL).await;
    apply(&db, TASKS_DDL).await;
    apply(&db, ITEMS_DDL).await;
    apply(&db, COMBOS_DDL).await;
    db
}

async fn audit_rows_for(
    db: &DatabaseConnection,
    table: &str,
    id: &str,
) -> Vec<seaorm_auto_audit::audits::Model> {
    Audits::find()
        .filter(seaorm_auto_audit::audits::Column::AuditableTable.eq(table))
        .filter(seaorm_auto_audit::audits::Column::AuditableId.eq(id))
        .all(db)
        .await
        .expect("audit rows should load")
}

fn make_id() -> String {
    Uuid::new_v4().to_string()
}

mod after_create_post {
    use super::*;

    pub static CALLS: AtomicUsize = AtomicUsize::new(0);
    pub static AUDIT_ROWS_SEEN: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(column_type = "Text")]
        pub title: String,
        #[sea_orm(column_type = "Text")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl seaorm_auto_audit::Auditable for Entity {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel,
        after_create: |model, db| async move {
            CALLS.fetch_add(1, Ordering::SeqCst);
            let count = Audits::find()
                .filter(seaorm_auto_audit::audits::Column::AuditableTable.eq("posts"))
                .filter(seaorm_auto_audit::audits::Column::AuditableId.eq(model.id.clone()))
                .all(db)
                .await?
                .len();
            AUDIT_ROWS_SEEN.store(count, Ordering::SeqCst);
            Ok(())
        },
    );
}

mod after_update_note {
    use super::*;

    pub static CALLS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "notes")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(column_type = "Text")]
        pub title: String,
        #[sea_orm(column_type = "Text")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl seaorm_auto_audit::Auditable for Entity {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel,
        after_update: |_model, _db| async move {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
}

mod after_delete_task {
    use super::*;

    pub static CALLS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "tasks")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(column_type = "Text")]
        pub title: String,
        #[sea_orm(column_type = "Text")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl seaorm_auto_audit::Auditable for Entity {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel,
        after_delete: |_am, _db| async move {
            CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
}

mod before_update_item {
    use super::*;

    pub static CALLS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "items")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(column_type = "Text")]
        pub title: String,
        #[sea_orm(column_type = "Text")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl seaorm_auto_audit::Auditable for Entity {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel,
        before_update: |mut am, _db| async move {
            CALLS.fetch_add(1, Ordering::SeqCst);
            am.title = Set("modified-by-hook".to_owned());
            Ok(am)
        },
    );
}

mod failing_after_create {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "posts")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(column_type = "Text")]
        pub title: String,
        #[sea_orm(column_type = "Text")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl seaorm_auto_audit::Auditable for Entity {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel,
        after_create: |_model, _db| async move {
            Err(sea_orm::DbErr::Custom("boom".to_owned()))
        },
    );
}

// Multiple options in non-default order to prove "any subset, any order".
mod combo_entity {
    use super::*;

    pub static CREATE_CALLS: AtomicUsize = AtomicUsize::new(0);
    pub static UPDATE_CALLS: AtomicUsize = AtomicUsize::new(0);
    pub static DELETE_CALLS: AtomicUsize = AtomicUsize::new(0);

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "combos")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: String,
        #[sea_orm(column_type = "Text")]
        pub title: String,
        #[sea_orm(column_type = "Text")]
        pub body: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl seaorm_auto_audit::Auditable for Entity {}

    // Intentionally not in declaration order of the match arms; also a subset
    // (no before_update) to prove subset+order.
    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel,
        after_delete: |_am, _db| async move {
            DELETE_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
        after_create: |_model, _db| async move {
            CREATE_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
        after_update: |_model, _db| async move {
            UPDATE_CALLS.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
}

#[tokio::test]
async fn after_create_fires_once_and_sees_audit_row() {
    let db = database().await;
    let actor = Uuid::new_v4();
    let id = make_id();

    // Insert (create) should fire after_create.
    let before_calls = after_create_post::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        after_create_post::ActiveModel {
            id: Set(id.clone()),
            title: Set("hello".to_owned()),
            body: Set("world".to_owned()),
        }
        .insert(&db)
        .await
        .expect("insert should succeed");
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");

    assert_eq!(
        after_create_post::CALLS.load(Ordering::SeqCst),
        before_calls + 1,
        "after_create should fire once on insert"
    );
    assert_eq!(
        after_create_post::AUDIT_ROWS_SEEN.load(Ordering::SeqCst),
        1,
        "after_create should see the audit row written by standard logic"
    );

    // Update should NOT fire after_create.
    let calls_after_insert = after_create_post::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        let mut am: after_create_post::ActiveModel =
            after_create_post::Entity::find_by_id(id.clone())
                .one(&db)
                .await?
                .expect("row exists")
                .into_active_model();
        am.title = Set("changed".to_owned());
        am.update(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");

    assert_eq!(
        after_create_post::CALLS.load(Ordering::SeqCst),
        calls_after_insert,
        "after_create must not fire on update"
    );

    // Delete should NOT fire after_create.
    let calls_after_update = after_create_post::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        let am: after_create_post::ActiveModel = after_create_post::Entity::find_by_id(id.clone())
            .one(&db)
            .await?
            .expect("row exists")
            .into_active_model();
        am.delete(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");

    assert_eq!(
        after_create_post::CALLS.load(Ordering::SeqCst),
        calls_after_update,
        "after_create must not fire on delete"
    );

    // Sanity: the audit rows themselves exist (create + update + delete = 3).
    let rows = audit_rows_for(&db, "posts", &id).await;
    let actions: Vec<_> = rows.iter().map(|r| r.action.as_str()).collect();
    assert!(actions.contains(&"create"));
    assert!(actions.contains(&"update"));
    assert!(actions.contains(&"delete"));
}

#[tokio::test]
async fn after_update_fires_once_only_on_update() {
    let db = database().await;
    let actor = Uuid::new_v4();
    let id = make_id();

    // Insert should NOT fire after_update.
    let before = after_update_note::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        after_update_note::ActiveModel {
            id: Set(id.clone()),
            title: Set("hello".to_owned()),
            body: Set("world".to_owned()),
        }
        .insert(&db)
        .await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        after_update_note::CALLS.load(Ordering::SeqCst),
        before,
        "after_update must not fire on insert"
    );

    // Update SHOULD fire after_update.
    let before_update = after_update_note::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        let mut am: after_update_note::ActiveModel =
            after_update_note::Entity::find_by_id(id.clone())
                .one(&db)
                .await?
                .expect("row exists")
                .into_active_model();
        am.title = Set("changed".to_owned());
        am.update(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        after_update_note::CALLS.load(Ordering::SeqCst),
        before_update + 1,
        "after_update should fire once on update"
    );

    // Delete should NOT fire after_update.
    let before_delete = after_update_note::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        let am: after_update_note::ActiveModel = after_update_note::Entity::find_by_id(id.clone())
            .one(&db)
            .await?
            .expect("row exists")
            .into_active_model();
        am.delete(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        after_update_note::CALLS.load(Ordering::SeqCst),
        before_delete,
        "after_update must not fire on delete"
    );
}

#[tokio::test]
async fn after_delete_fires_once_only_on_delete() {
    let db = database().await;
    let actor = Uuid::new_v4();
    let id = make_id();

    // Insert should NOT fire after_delete.
    let before = after_delete_task::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        after_delete_task::ActiveModel {
            id: Set(id.clone()),
            title: Set("hello".to_owned()),
            body: Set("world".to_owned()),
        }
        .insert(&db)
        .await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        after_delete_task::CALLS.load(Ordering::SeqCst),
        before,
        "after_delete must not fire on insert"
    );

    // Update should NOT fire after_delete.
    let before_update = after_delete_task::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        let mut am: after_delete_task::ActiveModel =
            after_delete_task::Entity::find_by_id(id.clone())
                .one(&db)
                .await?
                .expect("row exists")
                .into_active_model();
        am.title = Set("changed".to_owned());
        am.update(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        after_delete_task::CALLS.load(Ordering::SeqCst),
        before_update,
        "after_delete must not fire on update"
    );

    // Delete SHOULD fire after_delete.
    let before_delete = after_delete_task::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        let am: after_delete_task::ActiveModel = after_delete_task::Entity::find_by_id(id.clone())
            .one(&db)
            .await?
            .expect("row exists")
            .into_active_model();
        am.delete(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        after_delete_task::CALLS.load(Ordering::SeqCst),
        before_delete + 1,
        "after_delete should fire once on delete"
    );
}

#[tokio::test]
async fn before_update_fires_only_on_update_and_can_modify_model() {
    let db = database().await;
    let actor = Uuid::new_v4();
    let id = make_id();

    // Insert should NOT fire before_update.
    let before = before_update_item::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        before_update_item::ActiveModel {
            id: Set(id.clone()),
            title: Set("original".to_owned()),
            body: Set("body".to_owned()),
        }
        .insert(&db)
        .await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        before_update_item::CALLS.load(Ordering::SeqCst),
        before,
        "before_update must not fire on insert"
    );

    // Update SHOULD fire before_update and modify the model.
    let before_update = before_update_item::CALLS.load(Ordering::SeqCst);
    scope(Some(actor.into()), async {
        let mut am: before_update_item::ActiveModel =
            before_update_item::Entity::find_by_id(id.clone())
                .one(&db)
                .await?
                .expect("row exists")
                .into_active_model();
        am.body = Set("changed-body".to_owned());
        am.update(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        before_update_item::CALLS.load(Ordering::SeqCst),
        before_update + 1,
        "before_update should fire once on update"
    );

    // The modification made by before_update should be what got saved.
    let saved = before_update_item::Entity::find_by_id(id.clone())
        .one(&db)
        .await
        .expect("query should succeed")
        .expect("row exists");
    assert_eq!(saved.title, "modified-by-hook");
    assert_eq!(saved.body, "changed-body");

    // The audit row for the update should record the modified title as the after state.
    let rows = audit_rows_for(&db, "items", &id).await;
    let update_row = rows
        .iter()
        .find(|r| r.action == "update")
        .expect("update audit row should exist");
    let after = update_row
        .after_content
        .as_ref()
        .expect("update should have after_content");
    assert_eq!(
        after.get("title").and_then(|v| v.as_str()),
        Some("modified-by-hook"),
        "audited after state should include the hook's modification"
    );
}

#[tokio::test]
async fn after_create_error_rolls_back_data_and_audit_row() {
    let db = database().await;
    let actor = Uuid::new_v4();
    let id = make_id();

    let txn = db.begin().await.expect("transaction should begin");
    let res = scope(Some(actor.into()), async {
        failing_after_create::ActiveModel {
            id: Set(id.clone()),
            title: Set("hello".to_owned()),
            body: Set("world".to_owned()),
        }
        .insert(&txn)
        .await
    })
    .await;

    let err = res.expect_err("save should fail when after_create errors");
    assert!(
        err.to_string().contains("boom"),
        "error should come from the hook, got: {err}"
    );

    txn.rollback().await.expect("rollback should succeed");

    let data = failing_after_create::Entity::find_by_id(id.clone())
        .one(&db)
        .await
        .expect("query should succeed");
    assert!(data.is_none(), "data row must be absent after rollback");

    let rows = audit_rows_for(&db, "posts", &id).await;
    assert!(
        rows.is_empty(),
        "audit row must be absent after rollback, got {rows:?}"
    );
}

#[tokio::test]
async fn subset_in_any_order_works() {
    let db = database().await;
    let actor = Uuid::new_v4();
    let id = make_id();

    let before_create = combo_entity::CREATE_CALLS.load(Ordering::SeqCst);
    let before_update = combo_entity::UPDATE_CALLS.load(Ordering::SeqCst);
    let before_delete = combo_entity::DELETE_CALLS.load(Ordering::SeqCst);

    // create
    scope(Some(actor.into()), async {
        combo_entity::ActiveModel {
            id: Set(id.clone()),
            title: Set("hello".to_owned()),
            body: Set("world".to_owned()),
        }
        .insert(&db)
        .await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        combo_entity::CREATE_CALLS.load(Ordering::SeqCst),
        before_create + 1
    );
    assert_eq!(
        combo_entity::UPDATE_CALLS.load(Ordering::SeqCst),
        before_update
    );
    assert_eq!(
        combo_entity::DELETE_CALLS.load(Ordering::SeqCst),
        before_delete
    );

    // update
    scope(Some(actor.into()), async {
        let mut am: combo_entity::ActiveModel = combo_entity::Entity::find_by_id(id.clone())
            .one(&db)
            .await?
            .expect("row exists")
            .into_active_model();
        am.title = Set("changed".to_owned());
        am.update(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        combo_entity::CREATE_CALLS.load(Ordering::SeqCst),
        before_create + 1
    );
    assert_eq!(
        combo_entity::UPDATE_CALLS.load(Ordering::SeqCst),
        before_update + 1
    );
    assert_eq!(
        combo_entity::DELETE_CALLS.load(Ordering::SeqCst),
        before_delete
    );

    // delete
    scope(Some(actor.into()), async {
        let am: combo_entity::ActiveModel = combo_entity::Entity::find_by_id(id.clone())
            .one(&db)
            .await?
            .expect("row exists")
            .into_active_model();
        am.delete(&db).await?;
        Ok::<_, sea_orm::DbErr>(())
    })
    .await
    .expect("scope should succeed");
    assert_eq!(
        combo_entity::CREATE_CALLS.load(Ordering::SeqCst),
        before_create + 1
    );
    assert_eq!(
        combo_entity::UPDATE_CALLS.load(Ordering::SeqCst),
        before_update + 1
    );
    assert_eq!(
        combo_entity::DELETE_CALLS.load(Ordering::SeqCst),
        before_delete + 1
    );
}

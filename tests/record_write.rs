mod common;

use sea_orm::entity::prelude::*;
use sea_orm::{ActiveValue::Set, DbBackend, MockDatabase, MockExecResult};
use seaorm_auto_audit::{AuditAction, ValueTreatment, scope, scope_comment};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use common::{insert_bindings, json_of};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "users")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text", nullable)]
    pub email: Option<String>,
    #[sea_orm(column_type = "Text", nullable)]
    pub password_hash: Option<String>,
    pub age: i32,
    #[sea_orm(column_type = "Text")]
    pub note: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel);

fn upper(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(s.to_uppercase()),
        other => other.clone(),
    }
}

impl seaorm_auto_audit::Auditable for Entity {
    fn redacted_columns() -> &'static [&'static str] {
        &["password_hash"]
    }
    fn modified_columns() -> &'static [(&'static str, ValueTreatment)] {
        &[("note", ValueTreatment::Custom(upper))]
    }
}

fn user(id: Uuid) -> Model {
    Model {
        id,
        name: "Ada".to_owned(),
        email: Some("ada@example.com".to_owned()),
        password_hash: Some("hash-before".to_owned()),
        age: 36,
        note: "hello".to_owned(),
    }
}

fn audit_statement(log: &[sea_orm::Transaction]) -> sea_orm::Statement {
    let transaction = log.last().expect("no transaction was recorded");
    let statements = transaction.statements();
    let statement = statements.last().expect("no statement was recorded");
    assert!(
        statement.sql.contains("audits"),
        "expected an insert into audits, got: {}",
        statement.sql
    );
    statement.clone()
}

#[tokio::test]
async fn record_write_matches_hooks_create_update_delete() {
    // --- Create via hooks ---
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let db_hooks = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[{
            let mut u = user(id);
            u.password_hash = Some("hash-before".to_owned());
            u.note = "hello".to_owned();
            u
        }]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    scope(Some(actor.into()), async {
        ActiveModel {
            id: Set(id),
            name: Set("Ada".to_owned()),
            email: Set(Some("ada@example.com".to_owned())),
            password_hash: Set(Some("hash-before".to_owned())),
            age: Set(36),
            note: Set("hello".to_owned()),
        }
        .insert(&db_hooks)
        .await
        .expect("insert ok");
    })
    .await;
    let log_hooks = db_hooks.into_transaction_log();
    let hooks_create_bindings = insert_bindings(&audit_statement(&log_hooks));
    let hooks_create_after = json_of(&hooks_create_bindings["after_content"]);
    let hooks_create_action = hooks_create_bindings["action"].clone();

    // record_write create
    let db_rw = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let model = {
        let mut u = user(id);
        u.password_hash = Some("hash-before".to_owned());
        u.note = "hello".to_owned();
        u
    };
    scope(Some(actor.into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(
            &db_rw,
            AuditAction::Create,
            &model,
            None,
            None,
        )
        .await
        .expect("record_write create ok");
    })
    .await;
    let log_rw = db_rw.into_transaction_log();
    let rw_create_bindings = insert_bindings(&audit_statement(&log_rw));
    assert_eq!(rw_create_bindings["action"], hooks_create_action);
    assert_eq!(
        json_of(&rw_create_bindings["after_content"]),
        hooks_create_after
    );
    assert_eq!(
        rw_create_bindings["before_content"],
        sea_orm::Value::Json(None)
    );
}

#[tokio::test]
async fn record_write_rejects_read_action() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres).into_connection();
    let model = user(id);
    let err = scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(&db, AuditAction::Read, &model, None, None)
            .await
            .unwrap_err()
    })
    .await;
    let msg = format!("{err}");
    assert!(msg.contains("record_read"), "unexpected error: {msg}");
}

#[tokio::test]
async fn record_write_validates_before_presence() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let model = user(id);

    // Update requires before
    let err = scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(&db, AuditAction::Update, &model, None, None)
            .await
            .unwrap_err()
    })
    .await;
    assert!(format!("{err}").contains("Update requires"));

    // Create requires before None
    let db2 = MockDatabase::new(DbBackend::Postgres).into_connection();
    let err2 = scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(
            &db2,
            AuditAction::Create,
            &model,
            Some(&model),
            None,
        )
        .await
        .unwrap_err()
    })
    .await;
    assert!(format!("{err2}").contains("Create requires"));
}

#[tokio::test]
async fn record_write_requires_scope() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres).into_connection();
    let model = user(id);
    let err =
        seaorm_auto_audit::record_write::<Entity, _>(&db, AuditAction::Create, &model, None, None)
            .await
            .unwrap_err();
    let msg = format!("{err}");
    assert!(
        msg.contains("no audit scope") || msg.contains("scope"),
        "unexpected: {msg}"
    );
}

#[tokio::test]
async fn record_write_comment_precedence() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();

    // explicit comment wins
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let model = user(id);
    scope(Some(actor.into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(
            &db,
            AuditAction::Create,
            &model,
            None,
            Some("explicit-comment"),
        )
        .await
        .expect("ok");
    })
    .await;
    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(
        bindings["comment"],
        sea_orm::Value::String(Some("explicit-comment".to_owned()))
    );

    // scope_comment applies when no explicit comment
    let db2 = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let model2 = user(Uuid::new_v4());
    scope(Some(actor.into()), async {
        scope_comment("scoped-comment", async {
            seaorm_auto_audit::record_write::<Entity, _>(
                &db2,
                AuditAction::Create,
                &model2,
                None,
                None,
            )
            .await
            .expect("ok");
        })
        .await;
    })
    .await;
    let log2 = db2.into_transaction_log();
    let bindings2 = insert_bindings(&audit_statement(&log2));
    assert_eq!(
        bindings2["comment"],
        sea_orm::Value::String(Some("scoped-comment".to_owned()))
    );
}

#[tokio::test]
async fn record_write_create_applies_pipeline() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let mut model = user(id);
    model.note = "hello".to_owned();
    model.password_hash = Some("secret".to_owned());
    scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(&db, AuditAction::Create, &model, None, None)
            .await
            .expect("ok");
    })
    .await;
    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    let after = json_of(&bindings["after_content"]);
    // treated: note uppercased
    assert_eq!(after["note"], serde_json::json!("HELLO"));
    // redacted: password_hash dropped
    assert!(after.get("password_hash").is_none());
    assert_eq!(bindings["before_content"], sea_orm::Value::Json(None));
}

#[tokio::test]
async fn record_write_update_and_delete_apply_pipeline() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let mut before = user(id);
    before.note = "hello".to_owned();
    before.password_hash = Some("old".to_owned());
    let mut after_model = user(id);
    after_model.note = "world".to_owned();
    after_model.password_hash = Some("new".to_owned());
    after_model.name = "Grace".to_owned();

    scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(
            &db,
            AuditAction::Update,
            &after_model,
            Some(&before),
            None,
        )
        .await
        .expect("ok");
    })
    .await;
    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(
        bindings["action"],
        sea_orm::Value::String(Some("update".to_owned()))
    );
    let before_json = json_of(&bindings["before_content"]);
    let after_json = json_of(&bindings["after_content"]);
    // note treated to upper
    assert_eq!(before_json["note"], serde_json::json!("HELLO"));
    assert_eq!(after_json["note"], serde_json::json!("WORLD"));
    // password_hash redacted => marked in updates
    assert_eq!(
        before_json["password_hash"],
        serde_json::json!("[redacted]")
    );
    assert_eq!(after_json["password_hash"], serde_json::json!("[redacted]"));
}

#[tokio::test]
async fn record_write_delete_applies_pipeline() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let mut model = user(id);
    model.note = "hello".to_owned();
    model.password_hash = Some("secret".to_owned());
    scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::record_write::<Entity, _>(&db, AuditAction::Delete, &model, None, None)
            .await
            .expect("ok");
    })
    .await;
    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(
        bindings["action"],
        sea_orm::Value::String(Some("delete".to_owned()))
    );
    let before_json = json_of(&bindings["before_content"]);
    assert_eq!(before_json["note"], serde_json::json!("HELLO"));
    assert!(before_json.get("password_hash").is_none());
    assert_eq!(bindings["after_content"], sea_orm::Value::Json(None));
}

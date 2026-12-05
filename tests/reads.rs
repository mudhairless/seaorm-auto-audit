//! Read records, against SeaORM's `MockDatabase`.
//!
//! The fixture is a `charts` table: `ssn` is redacted and `internal_note`
//! is excluded, so the fetched-payload stripping is exercised against both
//! lists.

mod common;

use common::{insert_bindings, json_of};
use sea_orm::entity::prelude::*;
use sea_orm::{ActiveModelBehavior, DbBackend, MockDatabase, MockExecResult};
use seaorm_auto_audit::{record_read, record_reads, record_select, scope, scope_comment};
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "charts")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: Uuid,
    #[sea_orm(column_type = "Text")]
    pub name: String,
    #[sea_orm(column_type = "Text")]
    pub diagnosis: String,
    #[sea_orm(column_type = "Text")]
    pub ssn: String,
    #[sea_orm(column_type = "Text")]
    pub internal_note: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}

impl seaorm_auto_audit::Auditable for Entity {
    fn redacted_columns() -> &'static [&'static str] {
        &["ssn"]
    }

    fn excluded_columns() -> &'static [&'static str] {
        &["internal_note"]
    }
}

fn chart(id: Uuid) -> Model {
    Model {
        id,
        name: "Ada".to_owned(),
        diagnosis: "sprained ankle".to_owned(),
        ssn: "123-45-6789".to_owned(),
        internal_note: "vip".to_owned(),
    }
}

/// The audit statement of a transaction log: the last statement of the last
/// transaction.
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

fn mock_db() -> sea_orm::DatabaseConnection {
    MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection()
}

#[tokio::test]
async fn a_read_is_recorded_with_its_comment_and_fetched_columns() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let db = mock_db();

    scope(Some(actor.into()), async {
        record_read::<Entity, _>(
            &db,
            &chart(id),
            Some("opened for viewing"),
            Some(json!({
                "name": "Ada",
                "diagnosis": "sprained ankle",
                "ssn": "123-45-6789",
                "internal_note": "vip",
            })),
        )
        .await
        .expect("the read should be recorded");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(
        bindings["auditable_table"],
        sea_orm::Value::String(Some("charts".to_owned()))
    );
    assert_eq!(
        bindings["auditable_id"],
        sea_orm::Value::String(Some(id.to_string()))
    );
    assert_eq!(
        bindings["action"],
        sea_orm::Value::String(Some("read".to_owned()))
    );
    assert_eq!(
        bindings["updated_by_id"],
        sea_orm::Value::String(Some(actor.to_string()))
    );
    assert_eq!(
        bindings["comment"],
        sea_orm::Value::String(Some("opened for viewing".to_owned()))
    );
    assert_eq!(bindings["before_content"], sea_orm::Value::Json(None));
    assert_eq!(
        json_of(&bindings["after_content"]),
        json!({"name": "Ada", "diagnosis": "sprained ankle"}),
        "the fetched columns, minus the redacted and excluded keys"
    );
}

#[tokio::test]
async fn a_read_without_comment_or_fetched_still_records_the_event() {
    let id = Uuid::new_v4();
    let db = mock_db();

    scope(None, async {
        record_read::<Entity, _>(&db, &chart(id), None, None)
            .await
            .expect("the read should be recorded");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(
        bindings["action"],
        sea_orm::Value::String(Some("read".to_owned()))
    );
    assert_eq!(bindings["comment"], sea_orm::Value::String(None));
    assert_eq!(bindings["after_content"], sea_orm::Value::Json(None));
}

#[tokio::test]
async fn a_read_outside_a_scope_fails_and_writes_nothing() {
    let id = Uuid::new_v4();
    let db = mock_db();

    let error = record_read::<Entity, _>(&db, &chart(id), None, None)
        .await
        .expect_err("a read outside a scope must fail");

    assert!(error.to_string().contains("no audit scope"), "{error}");
    let log = db.into_transaction_log();
    assert!(log.is_empty(), "no statement should have run");
}

#[tokio::test]
async fn record_reads_records_a_page_in_one_statement() {
    let ids: Vec<Uuid> = (0..3).map(|_| Uuid::new_v4()).collect();
    let models: Vec<Model> = ids.iter().map(|id| chart(*id)).collect();
    let db = mock_db();

    scope(None, async {
        record_reads::<Entity, _>(
            &db,
            &models,
            Some("search results"),
            Some(json!({"name": null, "ssn": null})),
        )
        .await
        .expect("the reads should be recorded");
    })
    .await;

    let log = db.into_transaction_log();
    let audit_statements: Vec<_> = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .filter(|statement| statement.sql.contains("audits"))
        .collect();
    assert_eq!(
        audit_statements.len(),
        1,
        "one statement for the whole page"
    );

    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(
        bindings["comment"],
        sea_orm::Value::String(Some("search results".to_owned()))
    );
    assert_eq!(
        json_of(&bindings["after_content"]),
        json!({"name": null}),
        "the exposed columns, with the redacted key stripped"
    );
}

#[tokio::test]
async fn a_fetched_value_that_is_not_an_object_is_rejected() {
    let id = Uuid::new_v4();
    let db = mock_db();

    let result = scope(None, async {
        record_read::<Entity, _>(&db, &chart(id), None, Some(json!(["name", "diagnosis"]))).await
    })
    .await;

    let error = result.expect_err("a non-object fetched value must be refused");
    assert!(
        error
            .to_string()
            .contains("`fetched` must be a JSON object"),
        "{error}"
    );
    let log = db.into_transaction_log();
    assert!(log.is_empty(), "no statement should have run");
}

#[tokio::test]
async fn an_explicit_read_comment_wins_over_scope_comment() {
    let id = Uuid::new_v4();
    let db = mock_db();

    scope(None, async {
        scope_comment("scope comment", async {
            record_read::<Entity, _>(&db, &chart(id), Some("opened for viewing"), None)
                .await
                .expect("the read should be recorded");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        sea_orm::Value::String(Some("opened for viewing".to_owned()))
    );
}

#[tokio::test]
async fn a_read_without_an_explicit_comment_uses_scope_comment() {
    let id = Uuid::new_v4();
    let db = mock_db();

    scope(None, async {
        scope_comment("opened from case review", async {
            record_read::<Entity, _>(&db, &chart(id), None, None)
                .await
                .expect("the read should be recorded");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        sea_orm::Value::String(Some("opened from case review".to_owned()))
    );
}

#[tokio::test]
async fn record_select_returns_the_models_and_records_one_read_per_model() {
    let ids: Vec<Uuid> = (0..3).map(|_| Uuid::new_v4()).collect();
    let models: Vec<Model> = ids.iter().map(|id| chart(*id)).collect();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([models.clone()])
        .append_exec_results([MockExecResult {
            rows_affected: 3,
            ..Default::default()
        }])
        .into_connection();

    let returned = scope(None, async {
        record_select::<Entity, _>(&db, Entity::find(), Some("list view"))
            .await
            .expect("the select should be recorded")
    })
    .await;

    assert_eq!(returned, models);

    let log = db.into_transaction_log();
    let audit_statements: Vec<_> = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .filter(|statement| statement.sql.contains("audits"))
        .collect();
    assert_eq!(
        audit_statements.len(),
        1,
        "one statement for the whole batch"
    );

    let statement = audit_statement(&log);
    let all = common::insert_bindings_all(&statement);
    assert_eq!(all.len(), 3);
    for (row, id) in all.iter().zip(ids.iter()) {
        assert_eq!(
            row["action"],
            sea_orm::Value::String(Some("read".to_owned()))
        );
        assert_eq!(
            row["comment"],
            sea_orm::Value::String(Some("list view".to_owned()))
        );
        assert_eq!(
            row["auditable_id"],
            sea_orm::Value::String(Some(id.to_string()))
        );
        // Each row's stored payload equals that model's own JSON, with
        // redacted and excluded keys stripped.
        assert_eq!(
            json_of(&row["after_content"]),
            json!({
                "id": *id,
                "name": "Ada",
                "diagnosis": "sprained ankle",
            })
        );
        assert_eq!(row["before_content"], sea_orm::Value::Json(None));
    }
}

#[tokio::test]
async fn record_select_strips_redacted_and_excluded_columns_from_each_payload() {
    let ids: Vec<Uuid> = (0..2).map(|_| Uuid::new_v4()).collect();
    let models: Vec<Model> = ids.iter().map(|id| chart(*id)).collect();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([models.clone()])
        .append_exec_results([MockExecResult {
            rows_affected: 2,
            ..Default::default()
        }])
        .into_connection();

    scope(None, async {
        record_select::<Entity, _>(&db, Entity::find(), None)
            .await
            .expect("the select should be recorded");
    })
    .await;

    let statement = audit_statement(&db.into_transaction_log());
    let all = common::insert_bindings_all(&statement);
    for row in &all {
        let payload = json_of(&row["after_content"]);
        let object = payload.as_object().expect("payload is an object");
        assert!(
            !object.contains_key("ssn"),
            "redacted column must not appear: {payload}"
        );
        assert!(
            !object.contains_key("internal_note"),
            "excluded column must not appear: {payload}"
        );
    }
}

#[tokio::test]
async fn record_select_empty_inside_scope_returns_empty_and_writes_nothing() {
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([Vec::<Model>::new()])
        .into_connection();

    let returned = scope(None, async {
        record_select::<Entity, _>(&db, Entity::find(), None)
            .await
            .expect("empty select inside a scope should succeed")
    })
    .await;

    assert!(returned.is_empty());
    let log = db.into_transaction_log();
    // The select ran; no audit insert should have run.
    let audit_statements: Vec<_> = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .filter(|statement| statement.sql.contains("audits"))
        .collect();
    assert!(
        audit_statements.is_empty(),
        "no audit row should be written for an empty select"
    );
}

#[tokio::test]
async fn record_select_outside_a_scope_fails() {
    let db = mock_db();

    let error = record_select::<Entity, _>(&db, Entity::find(), None)
        .await
        .expect_err("a select outside a scope must fail");

    assert!(error.to_string().contains("no audit scope"), "{error}");
    let log = db.into_transaction_log();
    assert!(log.is_empty(), "no statement should have run");
}

#[tokio::test]
async fn record_select_explicit_comment_wins_over_scope_comment() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([vec![chart(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(None, async {
        scope_comment("scope comment", async {
            record_select::<Entity, _>(&db, Entity::find(), Some("opened for viewing"))
                .await
                .expect("the select should be recorded");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        sea_orm::Value::String(Some("opened for viewing".to_owned()))
    );
}

#[tokio::test]
async fn record_select_without_explicit_comment_uses_scope_comment() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([vec![chart(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(None, async {
        scope_comment("opened from case review", async {
            record_select::<Entity, _>(&db, Entity::find(), None)
                .await
                .expect("the select should be recorded");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        sea_orm::Value::String(Some("opened from case review".to_owned()))
    );
}

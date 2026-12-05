//! The redaction rules, on their own.

use seaorm_auto_audit::redact::{REDACTED, drop_columns, reconcile};
use serde_json::json;

#[test]
fn a_redacted_column_is_dropped_entirely() {
    let mut snapshot = json!({
        "id": "a-uuid",
        "name": "Ada",
        "password_hash": "a-hash",
    });

    drop_columns(&mut snapshot, &["password_hash"]);

    assert_eq!(
        snapshot,
        json!({"id": "a-uuid", "name": "Ada"}),
        "the column is gone, not blanked"
    );
}

#[test]
fn dropping_a_column_that_is_not_there_is_harmless() {
    let mut snapshot = json!({"name": "Ada"});

    drop_columns(&mut snapshot, &["password_hash", "key_hash"]);

    assert_eq!(snapshot, json!({"name": "Ada"}));
}

#[test]
fn a_snapshot_that_is_not_an_object_is_left_alone() {
    let mut snapshot = json!("not a row");

    drop_columns(&mut snapshot, &["password_hash"]);

    assert_eq!(snapshot, json!("not a row"));
}

#[test]
fn a_changed_column_is_marked_on_both_sides() {
    let mut before = json!({"name": "Ada", "password_hash": "old"});
    let mut after = json!({"name": "Ada", "password_hash": "new"});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));
}

#[test]
fn an_unchanged_column_is_dropped_from_both_sides() {
    let mut before = json!({"name": "Ada", "password_hash": "same"});
    let mut after = json!({"name": "Grace", "password_hash": "same"});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert!(before.get("password_hash").is_none());
    assert!(after.get("password_hash").is_none());
    assert_eq!(before["name"], json!("Ada"));
    assert_eq!(after["name"], json!("Grace"));
}

#[test]
fn a_column_that_appears_on_one_side_only_is_a_change() {
    let mut before = json!({"name": "Ada"});
    let mut after = json!({"name": "Ada", "password_hash": "new"});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));
}

#[test]
fn a_column_that_disappears_is_a_change() {
    let mut before = json!({"name": "Ada", "password_hash": "old"});
    let mut after = json!({"name": "Ada"});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));
}

#[test]
fn a_null_value_that_stays_null_is_unchanged() {
    let mut before = json!({"name": "Ada", "password_hash": null});
    let mut after = json!({"name": "Grace", "password_hash": null});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert!(before.get("password_hash").is_none());
    assert!(after.get("password_hash").is_none());
}

#[test]
fn a_null_value_that_becomes_a_value_is_a_change() {
    let mut before = json!({"name": "Ada", "password_hash": null});
    let mut after = json!({"name": "Ada", "password_hash": "new"});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));
}

#[test]
fn a_value_that_becomes_null_is_a_change() {
    let mut before = json!({"name": "Ada", "password_hash": "old"});
    let mut after = json!({"name": "Ada", "password_hash": null});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));
}

#[test]
fn several_columns_are_handled_one_by_one() {
    let mut before = json!({
        "name": "Ada",
        "password_hash": "old",
        "key_hash": "same",
        "key_prefix": "ftg_",
    });
    let mut after = json!({
        "name": "Grace",
        "password_hash": "new",
        "key_hash": "same",
        "key_prefix": "ftg_",
    });

    reconcile(&mut before, &mut after, &["password_hash", "key_hash"]);

    // The password moved: marked on both sides.
    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));
    // The key hash did not: dropped from both sides.
    assert!(before.get("key_hash").is_none());
    assert!(after.get("key_hash").is_none());
    // The public half of the key did not change, so it is dropped like
    // every other unchanged column.
    assert!(before.get("key_prefix").is_none());
    assert!(after.get("key_prefix").is_none());
}

#[test]
fn a_column_in_neither_snapshot_is_left_alone() {
    let mut before = json!({"name": "Ada"});
    let mut after = json!({"name": "Grace"});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert_eq!(before, json!({"name": "Ada"}));
    assert_eq!(after, json!({"name": "Grace"}));
}

#[test]
fn unchanged_plain_columns_are_dropped_and_changed_ones_kept() {
    let mut before = json!({"id": 1, "name": "Ada", "age": 36, "email": null});
    let mut after = json!({"id": 1, "name": "Grace", "age": 36, "email": null});

    reconcile(&mut before, &mut after, &[]);

    assert_eq!(before, json!({"name": "Ada"}));
    assert_eq!(after, json!({"name": "Grace"}));
}

#[test]
fn a_pair_with_no_changes_is_empty() {
    let mut before = json!({"name": "Ada", "password_hash": "same"});
    let mut after = json!({"name": "Ada", "password_hash": "same"});

    reconcile(&mut before, &mut after, &["password_hash"]);

    assert_eq!(before, json!({}));
    assert_eq!(after, json!({}));
    assert!(seaorm_auto_audit::redact::holds_no_change(&before, &after));
}

#[test]
fn a_pair_with_a_change_holds_a_change() {
    let before = json!({"name": "Ada"});
    let after = json!({"name": "Grace"});

    assert!(!seaorm_auto_audit::redact::holds_no_change(&before, &after));
}

use seaorm_auto_audit::redact::{
    ValueTreatment, apply_treatments, prepare_snapshot, prepare_update, reconcile_with_treatments,
};

fn upper(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::String(s) => serde_json::Value::String(s.to_uppercase()),
        other => other.clone(),
    }
}

#[test]
fn redact_treatment_drops_on_create_snapshot() {
    let mut snapshot = json!({"name": "Ada", "secret": "top"});
    apply_treatments(&mut snapshot, &[("secret", ValueTreatment::Redact)]);
    assert_eq!(snapshot, json!({"name": "Ada"}));
}

#[test]
fn mask_treatment_keeps_edges() {
    let mut snapshot = json!({"token": "secret-token-value"});
    apply_treatments(
        &mut snapshot,
        &[(
            "token",
            ValueTreatment::Mask {
                keep_start: 2,
                keep_end: 2,
            },
        )],
    );
    assert_eq!(snapshot["token"], json!("se***ue"));
}

#[test]
fn mask_treatment_hides_short_string() {
    let mut snapshot = json!({"token": "abcd"});
    apply_treatments(
        &mut snapshot,
        &[(
            "token",
            ValueTreatment::Mask {
                keep_start: 2,
                keep_end: 2,
            },
        )],
    );
    assert_eq!(snapshot["token"], json!("********"));
}

#[test]
fn mask_treatment_at_exact_boundary_hides() {
    // length == keep_start + keep_end => hidden
    let mut snapshot = json!({"token": "abcde"});
    apply_treatments(
        &mut snapshot,
        &[(
            "token",
            ValueTreatment::Mask {
                keep_start: 2,
                keep_end: 3,
            },
        )],
    );
    assert_eq!(snapshot["token"], json!("********"));
}

#[test]
fn mask_treatment_non_string_uses_json_text() {
    let mut snapshot = json!({"code": 123456789});
    apply_treatments(
        &mut snapshot,
        &[(
            "code",
            ValueTreatment::Mask {
                keep_start: 2,
                keep_end: 2,
            },
        )],
    );
    // JSON text of 123456789 is "123456789" (9 chars)
    assert_eq!(snapshot["code"], json!("12***89"));
}

#[test]
fn base64_treatment_encodes_json_text() {
    let mut snapshot = json!({"email": "ada@example.com"});
    apply_treatments(&mut snapshot, &[("email", ValueTreatment::Base64)]);
    let encoded = snapshot["email"].as_str().expect("string");
    let decoded = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        encoded.as_bytes(),
    )
    .expect("base64");
    let decoded = String::from_utf8(decoded).expect("utf8");
    // JSON text of the string value includes quotes
    assert_eq!(
        decoded,
        serde_json::to_string(&json!("ada@example.com")).unwrap()
    );
    assert_eq!(decoded, "\"ada@example.com\"");
}

#[test]
fn custom_treatment_transforms_value() {
    let mut snapshot = json!({"name": "Ada"});
    apply_treatments(&mut snapshot, &[("name", ValueTreatment::Custom(upper))]);
    assert_eq!(snapshot["name"], json!("ADA"));
}

#[test]
fn prepare_snapshot_excluded_wins_over_treatment() {
    let mut snapshot = json!({"name": "Ada", "secret": "value"});
    prepare_snapshot(
        &mut snapshot,
        &[],
        &["secret"],
        &[("secret", ValueTreatment::Base64)],
    );
    assert!(snapshot.get("secret").is_none());
    assert_eq!(snapshot["name"], json!("Ada"));
}

#[test]
fn prepare_snapshot_treated_wins_over_redacted() {
    let mut snapshot = json!({"name": "Ada", "secret": "value"});
    prepare_snapshot(
        &mut snapshot,
        &["secret"],
        &[],
        &[("secret", ValueTreatment::Base64)],
    );
    assert!(snapshot.get("secret").is_some());
    let encoded = snapshot["secret"].as_str().unwrap();
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), "\"value\"");
}

#[test]
fn reconcile_with_treatments_redact_via_modified_marks_both_sides() {
    let mut before = json!({"name": "Ada", "password_hash": "old"});
    let mut after = json!({"name": "Ada", "password_hash": "new"});
    reconcile_with_treatments(
        &mut before,
        &mut after,
        &[],
        &[("password_hash", ValueTreatment::Redact)],
    );
    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));
}

#[test]
fn reconcile_with_treatments_mask_transforms_both_sides() {
    let mut before = json!({"name": "Ada", "token": "secret-token-old"});
    let mut after = json!({"name": "Ada", "token": "secret-token-new"});
    reconcile_with_treatments(
        &mut before,
        &mut after,
        &[],
        &[(
            "token",
            ValueTreatment::Mask {
                keep_start: 2,
                keep_end: 2,
            },
        )],
    );
    assert_eq!(before["token"], json!("se***ld"));
    assert_eq!(after["token"], json!("se***ew"));
    assert!(before.get("name").is_none());
}

#[test]
fn reconcile_with_treatments_unchanged_treated_is_dropped() {
    let mut before = json!({"name": "Ada", "token": "same-secret"});
    let mut after = json!({"name": "Grace", "token": "same-secret"});
    reconcile_with_treatments(
        &mut before,
        &mut after,
        &[],
        &[(
            "token",
            ValueTreatment::Mask {
                keep_start: 2,
                keep_end: 2,
            },
        )],
    );
    assert!(before.get("token").is_none());
    assert!(after.get("token").is_none());
    assert_eq!(before["name"], json!("Ada"));
}

#[test]
fn masked_middle_only_change_produces_no_audit_row() {
    // raw values differ, but masked output is the same => no change
    let mut before = json!({"name": "Ada", "token": "abSECRETyz"});
    let mut after = json!({"name": "Ada", "token": "abHIDDENyz"});
    reconcile_with_treatments(
        &mut before,
        &mut after,
        &[],
        &[(
            "token",
            ValueTreatment::Mask {
                keep_start: 2,
                keep_end: 2,
            },
        )],
    );
    assert_eq!(before, json!({}));
    assert_eq!(after, json!({}));
    assert!(seaorm_auto_audit::redact::holds_no_change(&before, &after));
}

#[test]
fn base64_round_trips_json_text() {
    let original = json!({"nested": [1, 2], "ok": true});
    let mut snapshot = json!({"payload": original.clone()});
    apply_treatments(&mut snapshot, &[("payload", ValueTreatment::Base64)]);
    let encoded = snapshot["payload"].as_str().unwrap();
    let decoded =
        base64::Engine::decode(&base64::engine::general_purpose::STANDARD, encoded).unwrap();
    let decoded = String::from_utf8(decoded).unwrap();
    assert_eq!(decoded, original.to_string());
    let parsed: serde_json::Value = serde_json::from_str(&decoded).unwrap();
    assert_eq!(parsed, original);
}

#[test]
fn prepare_update_treated_wins_over_redacted() {
    let mut before = json!({"secret": "old"});
    let mut after = json!({"secret": "new"});
    prepare_update(
        &mut before,
        &mut after,
        &["secret"],
        &[],
        &[("secret", ValueTreatment::Custom(upper))],
    );
    assert_eq!(before["secret"], json!("OLD"));
    assert_eq!(after["secret"], json!("NEW"));
}

#[test]
fn prepare_update_excluded_wins_over_treated() {
    let mut before = json!({"secret": "old", "name": "A"});
    let mut after = json!({"secret": "new", "name": "B"});
    prepare_update(
        &mut before,
        &mut after,
        &[],
        &["secret"],
        &[("secret", ValueTreatment::Custom(upper))],
    );
    assert!(before.get("secret").is_none());
    assert!(after.get("secret").is_none());
}

mod treated {
    use sea_orm::entity::prelude::*;
    use seaorm_auto_audit::ValueTreatment;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "treated")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        #[sea_orm(column_type = "Text")]
        pub name: String,
        #[sea_orm(column_type = "Text")]
        pub secret: String,
        #[sea_orm(column_type = "Text")]
        pub token: String,
        #[sea_orm(column_type = "Text")]
        pub email: String,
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
        fn modified_columns() -> &'static [(&'static str, ValueTreatment)] {
            &[
                ("secret", ValueTreatment::Redact),
                (
                    "token",
                    ValueTreatment::Mask {
                        keep_start: 2,
                        keep_end: 2,
                    },
                ),
                ("email", ValueTreatment::Base64),
                ("note", ValueTreatment::Custom(upper)),
            ]
        }
    }

    pub fn row(id: Uuid) -> Model {
        Model {
            id,
            name: "Ada".to_owned(),
            secret: "s3cret".to_owned(),
            token: "secret-token-value".to_owned(),
            email: "ada@example.com".to_owned(),
            note: "hello".to_owned(),
        }
    }
}

mod precedence {
    use sea_orm::entity::prelude::*;
    use seaorm_auto_audit::ValueTreatment;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "precedence")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: Uuid,
        #[sea_orm(column_type = "Text")]
        pub excluded_and_treated: String,
        #[sea_orm(column_type = "Text")]
        pub treated_and_redacted: String,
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
            &["treated_and_redacted"]
        }

        fn excluded_columns() -> &'static [&'static str] {
            &["excluded_and_treated"]
        }

        fn modified_columns() -> &'static [(&'static str, ValueTreatment)] {
            &[
                ("excluded_and_treated", ValueTreatment::Base64),
                ("treated_and_redacted", ValueTreatment::Custom(upper)),
            ]
        }
    }

    pub fn row(id: Uuid) -> Model {
        Model {
            id,
            excluded_and_treated: "drop-me".to_owned(),
            treated_and_redacted: "transform-me".to_owned(),
        }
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

fn insert_bindings(
    statement: &sea_orm::Statement,
) -> std::collections::BTreeMap<String, sea_orm::Value> {
    let columns = insert_columns(&statement.sql);
    let values: Vec<sea_orm::Value> = statement
        .values
        .as_ref()
        .map(|values| values.0.clone())
        .unwrap_or_default();
    columns.into_iter().zip(values).collect()
}

fn insert_columns(sql: &str) -> Vec<String> {
    let start = sql.find('(').expect("insert statement without columns");
    let end = start
        + sql[start..]
            .find(')')
            .expect("insert statement without columns");
    sql[start + 1..end]
        .split(',')
        .map(|column| column.trim().trim_matches(['"', '`']).to_owned())
        .collect()
}

fn json_of(value: &sea_orm::Value) -> serde_json::Value {
    match value {
        sea_orm::Value::Json(Some(json)) => (**json).clone(),
        other => panic!("expected a JSON value, got {other:?}"),
    }
}

#[tokio::test]
async fn treatments_apply_on_create_via_hooks() {
    use sea_orm::{ActiveModelTrait, DbBackend, MockDatabase, MockExecResult, Set};
    let id = uuid::Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[treated::row(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    seaorm_auto_audit::scope(Some(uuid::Uuid::new_v4().into()), async {
        treated::ActiveModel {
            id: Set(id),
            name: Set("Ada".to_owned()),
            secret: Set("s3cret".to_owned()),
            token: Set("secret-token-value".to_owned()),
            email: Set("ada@example.com".to_owned()),
            note: Set("hello".to_owned()),
        }
        .insert(&db)
        .await
        .expect("insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let after = json_of(&insert_bindings(&audit_statement(&log))["after_content"]);
    assert!(
        after.get("secret").is_none(),
        "Redact treatment drops on create"
    );
    assert_eq!(after["token"], json!("se***ue"));
    let decoded = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        after["email"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), "\"ada@example.com\"");
    assert_eq!(after["note"], json!("HELLO"));
    assert_eq!(after["name"], json!("Ada"));
}

#[tokio::test]
async fn treatments_apply_on_update_via_hooks() {
    use sea_orm::{
        ActiveModelTrait, ActiveValue::Unchanged, DbBackend, MockDatabase, MockExecResult, Set,
    };
    let id = uuid::Uuid::new_v4();
    let mut after_row = treated::row(id);
    after_row.secret = "new-secret".to_owned();
    after_row.token = "secret-token-OTHER".to_owned();
    after_row.email = "ada@new.example".to_owned();
    after_row.note = "world".to_owned();
    after_row.name = "Grace".to_owned();

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[treated::row(id)]])
        .append_query_results([[after_row]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    seaorm_auto_audit::scope(Some(uuid::Uuid::new_v4().into()), async {
        treated::ActiveModel {
            id: Unchanged(id),
            name: Set("Grace".to_owned()),
            secret: Set("new-secret".to_owned()),
            token: Set("secret-token-OTHER".to_owned()),
            email: Set("ada@new.example".to_owned()),
            note: Set("world".to_owned()),
        }
        .update(&db)
        .await
        .expect("update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    let before = json_of(&bindings["before_content"]);
    let after = json_of(&bindings["after_content"]);

    assert_eq!(before["secret"], json!("[redacted]"));
    assert_eq!(after["secret"], json!("[redacted]"));
    assert_eq!(before["token"], json!("se***ue"));
    assert_eq!(after["token"], json!("se***ER"));
    let before_email = String::from_utf8(
        base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            before["email"].as_str().unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    let after_email = String::from_utf8(
        base64::Engine::decode(
            &base64::engine::general_purpose::STANDARD,
            after["email"].as_str().unwrap(),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(before_email, "\"ada@example.com\"");
    assert_eq!(after_email, "\"ada@new.example\"");
    assert_eq!(before["note"], json!("HELLO"));
    assert_eq!(after["note"], json!("WORLD"));
}

#[tokio::test]
async fn treatments_apply_on_delete_via_hooks() {
    use sea_orm::{DbBackend, MockDatabase, MockExecResult, ModelTrait};
    let id = uuid::Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[treated::row(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    seaorm_auto_audit::scope(Some(uuid::Uuid::new_v4().into()), async {
        treated::row(id)
            .delete(&db)
            .await
            .expect("delete should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let before = json_of(&insert_bindings(&audit_statement(&log))["before_content"]);
    assert!(
        before.get("secret").is_none(),
        "Redact treatment drops on delete"
    );
    assert_eq!(before["token"], json!("se***ue"));
    let decoded = base64::Engine::decode(
        &base64::engine::general_purpose::STANDARD,
        before["email"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(String::from_utf8(decoded).unwrap(), "\"ada@example.com\"");
    assert_eq!(before["note"], json!("HELLO"));
}

#[tokio::test]
async fn treatments_apply_on_bulk_insert() {
    use sea_orm::{DbBackend, MockDatabase, MockExecResult, Set};
    let id = uuid::Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[treated::row(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    seaorm_auto_audit::scope(Some(uuid::Uuid::new_v4().into()), async {
        seaorm_auto_audit::insert_many::<treated::Entity, _, _>(
            &db,
            [treated::ActiveModel {
                id: Set(id),
                name: Set("Ada".to_owned()),
                secret: Set("s3cret".to_owned()),
                token: Set("secret-token-value".to_owned()),
                email: Set("ada@example.com".to_owned()),
                note: Set("hello".to_owned()),
            }],
        )
        .await
        .expect("bulk insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let after = json_of(&insert_bindings(&audit_statement(&log))["after_content"]);
    assert!(after.get("secret").is_none());
    assert_eq!(after["token"], json!("se***ue"));
    assert_eq!(after["note"], json!("HELLO"));
}

#[tokio::test]
async fn precedence_excluded_wins_and_treated_wins_over_redacted_on_create() {
    use sea_orm::{ActiveModelTrait, DbBackend, MockDatabase, MockExecResult, Set};
    let id = uuid::Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[precedence::row(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    seaorm_auto_audit::scope(Some(uuid::Uuid::new_v4().into()), async {
        precedence::ActiveModel {
            id: Set(id),
            excluded_and_treated: Set("drop-me".to_owned()),
            treated_and_redacted: Set("transform-me".to_owned()),
        }
        .insert(&db)
        .await
        .expect("insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let after = json_of(&insert_bindings(&audit_statement(&log))["after_content"]);
    assert!(
        after.get("excluded_and_treated").is_none(),
        "excluded wins over treated"
    );
    assert_eq!(
        after["treated_and_redacted"],
        json!("TRANSFORM-ME"),
        "treated wins over redacted"
    );
}

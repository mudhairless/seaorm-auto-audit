//! Identifiers that are not uuids: an entity with an integer primary key, and
//! the `AuditId` conversions the crate relies on.

mod common;

use common::{insert_bindings, json_of};
use sea_orm::entity::prelude::*;
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DbBackend, MockDatabase, MockExecResult, Value};
use seaorm_auto_audit::{AuditId, scope};
use serde::{Deserialize, Serialize};

/// A table whose primary key is an `i64`, to prove the auditable id does not
/// have to be a uuid.
#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "widgets")]
pub struct Model {
    #[sea_orm(primary_key, auto_increment = false)]
    pub id: i64,
    pub name: String,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel);

impl seaorm_auto_audit::Auditable for Entity {}

fn widget(id: i64) -> Model {
    Model {
        id,
        name: "Sprocket".to_owned(),
    }
}

mod gadgets {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    /// A table whose primary key is a `u64`, which SeaORM exposes as
    /// `Value::BigUnsigned` rather than `Value::BigInt`.
    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "gadgets")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: u64,
        pub name: String,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel);

    impl seaorm_auto_audit::Auditable for Entity {}
}

fn gadget(id: u64) -> gadgets::Model {
    gadgets::Model {
        id,
        name: "Cog".to_owned(),
    }
}

#[tokio::test]
async fn an_integer_key_is_stored_as_text_in_the_audit_row() {
    let id = 7_i64;
    let actor = 42_i64;
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[widget(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(actor.into()), async {
        ActiveModel {
            id: Set(id),
            name: Set("Sprocket".to_owned()),
        }
        .insert(&db)
        .await
        .expect("the insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let statement = log.last().unwrap().statements().last().unwrap();
    let bindings = insert_bindings(statement);

    assert_eq!(
        bindings["auditable_id"],
        Value::String(Some("7".to_owned())),
        "the integer key is stored in its text form"
    );
    assert_eq!(
        bindings["updated_by_id"],
        Value::String(Some("42".to_owned())),
        "the actor's integer id is stored in its text form"
    );

    let after = json_of(&bindings["after_content"]);
    assert_eq!(after["id"], serde_json::json!(7));
    assert_eq!(after["name"], serde_json::json!("Sprocket"));
}

#[tokio::test]
async fn a_u64_key_is_stored_as_text_in_the_audit_row() {
    let id = 7_u64;
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[gadget(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(None, async {
        gadgets::ActiveModel {
            id: Set(id),
            name: Set("Cog".to_owned()),
        }
        .insert(&db)
        .await
        .expect("the insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let statement = log.last().unwrap().statements().last().unwrap();
    let bindings = insert_bindings(statement);

    assert_eq!(
        bindings["auditable_id"],
        Value::String(Some("7".to_owned())),
        "the u64 key is stored in its text form"
    );
    assert_eq!(
        bindings["auditable_table"],
        Value::String(Some("gadgets".to_owned()))
    );

    let after = json_of(&bindings["after_content"]);
    assert_eq!(after["id"], serde_json::json!(7));
    assert_eq!(after["name"], serde_json::json!("Cog"));
}

#[tokio::test]
async fn audit_row_ids_are_uuid_v7() {
    let id = 7_i64;
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[widget(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(None, async {
        ActiveModel {
            id: Set(id),
            name: Set("Sprocket".to_owned()),
        }
        .insert(&db)
        .await
        .expect("the insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let statement = log.last().unwrap().statements().last().unwrap();
    let bindings = insert_bindings(statement);

    let Value::Uuid(Some(audit_id)) = bindings["id"] else {
        panic!(
            "the audit row id should be a uuid, got {:?}",
            bindings["id"]
        );
    };
    assert_eq!(audit_id.get_version_num(), 7, "audit row ids are UUIDv7");
}

#[test]
fn audit_ids_convert_from_the_common_key_types() {
    let uuid = uuid::Uuid::now_v7();

    assert_eq!(AuditId::from(uuid).as_str(), uuid.to_string());
    assert_eq!(AuditId::from(7_i64).as_str(), "7");
    assert_eq!(AuditId::from(7_u64).as_str(), "7");
    assert_eq!(AuditId::from(7_i32).as_str(), "7");
    assert_eq!(AuditId::from("widget-7").as_str(), "widget-7");
    assert_eq!(AuditId::from("widget-7".to_owned()).as_str(), "widget-7");

    let from_value = AuditId::from_value(&Value::BigInt(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
    let from_value = AuditId::from_value(&Value::TinyUnsigned(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
    let from_value = AuditId::from_value(&Value::SmallUnsigned(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
    let from_value = AuditId::from_value(&Value::Unsigned(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
    let from_value = AuditId::from_value(&Value::BigUnsigned(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
    let from_value = AuditId::from_value(&Value::String(Some("widget-7".to_owned()))).unwrap();
    assert_eq!(from_value.as_str(), "widget-7");
    let from_value = AuditId::from_value(&Value::Uuid(Some(uuid))).unwrap();
    assert_eq!(from_value.as_str(), uuid.to_string());
}

#[test]
fn an_unsupported_value_is_rejected_with_an_explanation() {
    let error =
        AuditId::from_value(&Value::Bool(Some(true))).expect_err("a boolean is not an identifier");
    assert!(error.to_string().contains("override `Auditable::audit_id`"));
}

#[test]
fn audit_ids_convert_from_the_rest_of_the_key_types() {
    let uuid = uuid::Uuid::now_v7();

    assert_eq!(AuditId::from(&uuid).as_str(), uuid.to_string());
    assert_eq!(AuditId::from(7_i8).as_str(), "7");
    assert_eq!(AuditId::from(7_i16).as_str(), "7");
    assert_eq!(AuditId::from(7_isize).as_str(), "7");
    assert_eq!(AuditId::from(7_u8).as_str(), "7");
    assert_eq!(AuditId::from(7_u16).as_str(), "7");
    assert_eq!(AuditId::from(7_u32).as_str(), "7");
    assert_eq!(AuditId::from(7_usize).as_str(), "7");

    let from_value = AuditId::from_value(&Value::Int(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
    let from_value = AuditId::from_value(&Value::SmallInt(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
    let from_value = AuditId::from_value(&Value::TinyInt(Some(7))).unwrap();
    assert_eq!(from_value.as_str(), "7");
}

#[test]
fn a_missing_value_is_not_an_identifier() {
    assert!(AuditId::from_value(&Value::BigInt(None)).is_err());
    assert!(AuditId::from_value(&Value::String(None)).is_err());
    assert!(AuditId::from_value(&Value::Uuid(None)).is_err());
}

#[test]
fn audit_ids_compare_and_order_as_their_text() {
    let uuid = uuid::Uuid::now_v7();
    let id = AuditId::from(uuid);

    // The four PartialEq impls: against &str, str and Uuid, from both sides.
    let text = uuid.to_string();
    assert!(id == text.as_str());
    assert!(id == *text.as_str());
    assert!(id == uuid);
    assert!(uuid == id);
    assert!(id != uuid::Uuid::now_v7());

    // Display and the conversions back out carry the same text.
    assert_eq!(id.to_string(), text);
    assert_eq!(String::from(id.clone()), text);
    assert_eq!(id.clone().into_string(), text);

    // Ordering is the text ordering the docs promise: "10" before "2".
    assert!(AuditId::from(10_i64) < AuditId::from(2_i64));
    let mut ids = [
        AuditId::from(2_i64),
        AuditId::from(10_i64),
        AuditId::from(1_i64),
    ];
    ids.sort();
    let ordered: Vec<&str> = ids.iter().map(AuditId::as_str).collect();
    assert_eq!(ordered, ["1", "10", "2"]);

    // The id hashes as its text, so it can key a map by value.
    let mut set = std::collections::HashSet::new();
    set.insert(AuditId::from(7_i64));
    assert!(set.contains(&AuditId::from(7_i64)));
}

#[test]
fn audit_ids_compare_both_ways_with_strings_and_borrow_as_str() {
    let id = AuditId::from("widget-7");

    // Forward and reverse string comparisons.
    assert!(id == "widget-7");
    assert!("widget-7" == id);
    let text: &str = "widget-7";
    assert!(id == text);
    assert!(text == id);
    assert!("other" != id);
    assert!(id != "other");

    // AsRef<str>.
    let as_ref: &str = id.as_ref();
    assert_eq!(as_ref, "widget-7");

    // Borrow<str> lets a HashMap keyed by AuditId be looked up by &str.
    let mut map = std::collections::HashMap::new();
    map.insert(AuditId::from("widget-7"), 42);
    map.insert(AuditId::from("widget-9"), 99);
    assert_eq!(map.get("widget-7"), Some(&42));
    assert_eq!(map.get("widget-9"), Some(&99));
    assert_eq!(map.get("missing"), None);
}

#[test]
fn audit_id_reverse_equality_with_str_and_str_ref() {
    let id = AuditId::from("widget-7");
    let s: &str = "widget-7";
    // Explicitly exercises PartialEq<AuditId> for &str and for str.
    assert!(<str as PartialEq<AuditId>>::eq(s, &id));
    assert!(<&str as PartialEq<AuditId>>::eq(&s, &id));
    assert!(!<str as PartialEq<AuditId>>::eq("other", &id));
}

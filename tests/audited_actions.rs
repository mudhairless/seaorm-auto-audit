mod common;

use sea_orm::entity::prelude::*;
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::{NotSet, Set, Unchanged},
    ColumnTrait, Condition, DbBackend, MockDatabase, MockExecResult, UpdateResult,
};
use seaorm_auto_audit::scope;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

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
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel);

impl seaorm_auto_audit::Auditable for Entity {
    fn redacted_columns() -> &'static [&'static str] {
        &["password_hash"]
    }
    fn audited_actions() -> &'static [seaorm_auto_audit::AuditAction] {
        &[seaorm_auto_audit::AuditAction::Create]
    }
}

fn user(id: Uuid) -> Model {
    Model {
        id,
        name: "Ada".to_owned(),
        email: Some("ada@example.com".to_owned()),
        password_hash: Some("hash-before".to_owned()),
        age: 36,
    }
}

fn audit_writes(log: &[sea_orm::Transaction]) -> usize {
    log.iter()
        .flat_map(|transaction| transaction.statements().iter())
        .filter(|statement| statement.sql.contains("audits"))
        .count()
}

#[tokio::test]
async fn only_create_is_audited_via_hooks() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();
    // Create: needs a query result? No: insert hook flow in audit_flows uses MockDatabase with append_query_results for select in before_save? Wait, for insert, before_save returns early (no stash) — so no SELECT. Then after_save writes audit. So mock setup for insert: append_query_results? No, looking back at audit_flows: "an_insert_writes_one_audit_row" does:
    // MockDatabase::new(DbBackend::Postgres).append_query_results([[user(id)]]).append_exec_results([MockExecResult{rows_affected:1}]) and then inserts. But in that test, the insert is done via ActiveModel::insert which triggers before_save (insert=true => no stash, no SELECT) then does INSERT, then after_save. So the first appended query result `[[user(id)]]` would be used if there was a SELECT — but there isn't for insert. That seems odd in the test setup shown? Or maybe I misread. Let me quickly recheck that test:
    // From audit_flows.rs: "an_insert_writes_one_audit_row": sets up `append_query_results([[user(id)]])` then `append_exec_results([MockExecResult{rows_affected:1}])` then does insert. So the query result might be consumed by something else? Or perhaps by the insert returning? On Postgres with returning, the insert exec returns results. Yes, `exec_with_returning` returns the inserted row(s). So the mock needs to provide that query result. Yes. And before_save for insert does not query, so no SELECT consumed — the first query result is the RETURNING result of the insert. Yes.
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]]) // returning result of insert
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
        }
        .insert(&db)
        .await
        .expect("insert ok");
    })
    .await;

    let log = db.into_transaction_log();
    assert_eq!(audit_writes(&log), 1, "create should be audited");

    // Update: should write nothing
    let id2 = Uuid::new_v4();
    let db2 = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id2)]]) // before_save SELECT
        .append_query_results([[{
            let mut u = user(id2);
            u.name = "Grace".to_owned();
            u
        }]]) // update RETURNING
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    scope(Some(actor.into()), async {
        ActiveModel {
            id: Unchanged(id2),
            name: Set("Grace".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .update(&db2)
        .await
        .expect("update ok");
    })
    .await;
    let log2 = db2.into_transaction_log();
    assert_eq!(audit_writes(&log2), 0, "update should not be audited");

    // Delete: should write nothing
    let id3 = Uuid::new_v4();
    let db3 = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id3)]]) // before_delete SELECT
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    scope(Some(actor.into()), async {
        ActiveModel {
            id: Unchanged(id3),
            name: NotSet,
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .delete(&db3)
        .await
        .expect("delete ok");
    })
    .await;
    let log3 = db3.into_transaction_log();
    assert_eq!(audit_writes(&log3), 0, "delete should not be audited");
}

#[tokio::test]
async fn bulk_wrappers_respect_audited_actions() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();

    // update_many: should behave like suspended (no audits, still does update)
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let res: UpdateResult = scope(Some(actor.into()), async {
        seaorm_auto_audit::update_many::<Entity, _>(
            &db,
            Condition::all().add(<Entity as sea_orm::EntityTrait>::Column::Id.eq(id)),
            ActiveModel {
                id: Unchanged(id),
                name: Set("Grace".to_owned()),
                email: NotSet,
                password_hash: NotSet,
                age: NotSet,
            },
        )
        .await
        .expect("update_many ok")
    })
    .await;
    assert_eq!(res.rows_affected, 1);
    assert_eq!(audit_writes(&db.into_transaction_log()), 0);

    // delete_many: should behave like suspended
    let db2 = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    let res2 = scope(Some(actor.into()), async {
        seaorm_auto_audit::delete_many::<Entity, _>(
            &db2,
            Condition::all().add(<Entity as sea_orm::EntityTrait>::Column::Id.eq(id)),
        )
        .await
        .expect("delete_many ok")
    })
    .await;
    assert_eq!(res2.rows_affected, 1);
    assert_eq!(audit_writes(&db2.into_transaction_log()), 0);
}

mod no_audit {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "users_noaudit")]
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
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel);

    impl seaorm_auto_audit::Auditable for Entity {
        fn redacted_columns() -> &'static [&'static str] {
            &["password_hash"]
        }
        fn audited_actions() -> &'static [seaorm_auto_audit::AuditAction] {
            &[]
        }
    }
}

#[tokio::test]
async fn empty_audited_actions_writes_nothing() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[no_audit::Model {
            id,
            name: "Ada".to_owned(),
            email: Some("ada@example.com".to_owned()),
            password_hash: Some("hash-before".to_owned()),
            age: 36,
        }]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();
    scope(Some(actor.into()), async {
        no_audit::ActiveModel {
            id: Set(id),
            name: Set("Ada".to_owned()),
            email: Set(Some("ada@example.com".to_owned())),
            password_hash: Set(Some("hash-before".to_owned())),
            age: Set(36),
        }
        .insert(&db)
        .await
        .expect("insert ok");
    })
    .await;
    assert_eq!(audit_writes(&db.into_transaction_log()), 0);
}

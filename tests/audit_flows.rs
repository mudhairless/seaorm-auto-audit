//! The three write paths, against SeaORM's `MockDatabase`.
//!
//! The mock records every statement it executes, so the tests can check what
//! the hooks wrote, in which order, and with which bound values.

mod common;

use common::{ActiveModel, Entity, insert_bindings, json_of, user};
use sea_orm::{
    ActiveModelTrait,
    ActiveValue::{NotSet, Set, Unchanged},
    DbBackend, DbErr, MockDatabase, MockExecResult, TransactionTrait, Value,
};
use seaorm_auto_audit::{
    REDACTED, after_save, before_save, scope, scope_comment, scope_suspended, write_records,
};
use serde_json::json;
use uuid::Uuid;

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

#[tokio::test]
async fn an_insert_writes_one_audit_row() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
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
        .expect("the insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 2, "the write and the audit row");

    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(
        bindings["auditable_table"],
        Value::String(Some("users".to_owned()))
    );
    assert_eq!(
        bindings["auditable_id"],
        Value::String(Some(id.to_string()))
    );
    assert_eq!(bindings["action"], Value::String(Some("create".to_owned())));
    assert_eq!(
        bindings["updated_by_id"],
        Value::String(Some(actor.to_string()))
    );

    // A create has no "before".
    assert_eq!(bindings["before_content"], Value::Json(None));

    // The "after" is the row the database returned, minus the credential.
    let after = json_of(&bindings["after_content"]);
    assert_eq!(after["name"], json!("Ada"));
    assert_eq!(after["age"], json!(36));
    assert!(after.get("password_hash").is_none());
}

#[tokio::test]
async fn an_update_records_the_before_and_after_state() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let mut after = user(id);
    after.name = "Grace".to_owned();
    after.age = 37;

    let db = MockDatabase::new(DbBackend::Postgres)
        // the `SELECT` in `before_save`
        .append_query_results([[user(id)]])
        // the `UPDATE ... RETURNING`
        .append_query_results([[after.clone()]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(actor.into()), async {
        ActiveModel {
            id: Unchanged(id),
            name: Set("Grace".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: Set(37),
        }
        .update(&db)
        .await
        .expect("the update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 3, "the read, the write and the audit row");

    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(bindings["action"], Value::String(Some("update".to_owned())));
    assert_eq!(
        bindings["auditable_id"],
        Value::String(Some(id.to_string()))
    );
    assert_eq!(
        bindings["updated_by_id"],
        Value::String(Some(actor.to_string()))
    );

    let before = json_of(&bindings["before_content"]);
    let after = json_of(&bindings["after_content"]);
    assert_eq!(before["name"], json!("Ada"));
    assert_eq!(after["name"], json!("Grace"));
    assert_eq!(before["age"], json!(36));
    assert_eq!(after["age"], json!(37));
}

#[tokio::test]
async fn a_delete_records_the_state_the_row_had() {
    let id = Uuid::new_v4();
    let actor = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the `SELECT` in `before_delete`
        .append_query_results([[user(id)]])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    scope(Some(actor.into()), async {
        ActiveModel {
            id: Unchanged(id),
            name: NotSet,
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .delete(&db)
        .await
        .expect("the delete should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 3, "the read, the delete and the audit row");

    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(bindings["action"], Value::String(Some("delete".to_owned())));
    assert_eq!(
        bindings["auditable_id"],
        Value::String(Some(id.to_string()))
    );
    assert_eq!(
        bindings["updated_by_id"],
        Value::String(Some(actor.to_string()))
    );

    // A delete has no "after".
    assert_eq!(bindings["after_content"], Value::Json(None));

    let before = json_of(&bindings["before_content"]);
    assert_eq!(before["name"], json!("Ada"));
    assert!(before.get("password_hash").is_none());
}

#[tokio::test]
async fn the_audit_row_is_written_on_the_handle_of_the_write() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    let txn = db.begin().await.expect("the transaction should start");
    scope(Some(Uuid::new_v4().into()), async {
        ActiveModel {
            id: Set(id),
            name: Set("Ada".to_owned()),
            email: Set(None),
            password_hash: Set(None),
            age: Set(36),
        }
        .insert(&txn)
        .await
        .expect("the insert should succeed");
    })
    .await;
    txn.commit().await.expect("the transaction should commit");

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 1, "everything happened in one transaction");

    let statements = log[0].statements();
    let sql: Vec<&str> = statements
        .iter()
        .map(|statement| statement.sql.as_str())
        .collect();
    assert!(
        sql[0].starts_with("BEGIN"),
        "expected the transaction to open first, got: {}",
        sql[0]
    );
    assert!(
        sql[sql.len() - 1].starts_with("COMMIT"),
        "expected the transaction to close last, got: {}",
        sql[sql.len() - 1]
    );
    assert!(
        sql.iter().any(|statement| statement.contains("\"audits\"")),
        "the audit row belongs to the transaction: {sql:?}"
    );
}

#[tokio::test]
async fn a_write_outside_a_scope_fails_before_touching_the_database() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .into_connection();

    let result = ActiveModel {
        id: Set(id),
        name: Set("Ada".to_owned()),
        email: Set(None),
        password_hash: Set(None),
        age: Set(36),
    }
    .insert(&db)
    .await;

    let Err(DbErr::Custom(message)) = result else {
        panic!("expected the write to fail without a scope");
    };
    assert!(
        message.contains("no audit scope"),
        "expected a missing-scope error, got: {message}"
    );

    let log = db.into_transaction_log();
    assert!(log.is_empty(), "the write never ran");
}

#[tokio::test]
async fn a_machine_made_change_is_audited_without_an_actor() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(None, async {
        ActiveModel {
            id: Set(id),
            name: Set("Ada".to_owned()),
            email: Set(None),
            password_hash: Set(None),
            age: Set(36),
        }
        .insert(&db)
        .await
        .expect("the insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));

    // Nobody was behind the change, but the change is still audited.
    assert_eq!(bindings["updated_by_id"], Value::String(None));
    assert_eq!(bindings["action"], Value::String(Some("create".to_owned())));
}

#[tokio::test]
async fn two_rows_of_one_scope_keep_their_own_before_state() {
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let mut second_after = user(second);
    second_after.name = "Grace".to_owned();

    let db = MockDatabase::new(DbBackend::Postgres)
        // first row: the `SELECT`, then the `UPDATE ... RETURNING`
        .append_query_results([[user(first)]])
        .append_query_results([[{
            let mut row = user(first);
            row.name = "Ada Lovelace".to_owned();
            row
        }]])
        // second row: the `SELECT`, then the `UPDATE ... RETURNING`
        .append_query_results([[user(second)]])
        .append_query_results([[second_after]])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        ActiveModel {
            id: Unchanged(first),
            name: Set("Ada Lovelace".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .update(&db)
        .await
        .expect("the first update should succeed");

        ActiveModel {
            id: Unchanged(second),
            name: Set("Grace".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .update(&db)
        .await
        .expect("the second update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let audit_rows: Vec<_> = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .filter(|statement| statement.sql.contains("audits"))
        .map(insert_bindings)
        .collect();

    assert_eq!(audit_rows.len(), 2, "one audit row per write");

    let first_row = audit_rows
        .iter()
        .find(|bindings| bindings["auditable_id"] == Value::String(Some(first.to_string())))
        .expect("an audit row for the first row");
    let second_row = audit_rows
        .iter()
        .find(|bindings| bindings["auditable_id"] == Value::String(Some(second.to_string())))
        .expect("an audit row for the second row");

    // Each audit row holds its own row's before-state.
    assert_eq!(
        json_of(&first_row["before_content"])["name"],
        json!("Ada"),
        "the first row's before-state"
    );
    assert_eq!(
        json_of(&second_row["before_content"])["name"],
        json!("Ada"),
        "the second row's before-state"
    );
    assert_eq!(
        json_of(&second_row["after_content"])["name"],
        json!("Grace")
    );
}

#[tokio::test]
async fn a_credential_change_is_marked_but_never_stored() {
    let id = Uuid::new_v4();
    let mut after = user(id);
    after.password_hash = Some("hash-after".to_owned());

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_query_results([[after]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        ActiveModel {
            id: Unchanged(id),
            name: NotSet,
            email: NotSet,
            password_hash: Set(Some("hash-after".to_owned())),
            age: NotSet,
        }
        .update(&db)
        .await
        .expect("the update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));

    let before = json_of(&bindings["before_content"]);
    let after = json_of(&bindings["after_content"]);

    // The column is present on both sides, marked, and holding no hash.
    assert_eq!(before["password_hash"], json!(REDACTED));
    assert_eq!(after["password_hash"], json!(REDACTED));

    // The raw hashes are nowhere in the audit row.
    let row = format!("{before}{after}");
    assert!(!row.contains("hash-before"), "the old hash leaked");
    assert!(!row.contains("hash-after"), "the new hash leaked");
}

#[tokio::test]
async fn an_unchanged_credential_is_dropped_from_the_audit_row() {
    let id = Uuid::new_v4();
    let mut after = user(id);
    after.name = "Grace".to_owned();

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_query_results([[after]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        ActiveModel {
            id: Unchanged(id),
            name: Set("Grace".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .update(&db)
        .await
        .expect("the update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));

    // The credential did not move, so it says nothing: it is dropped.
    assert!(
        json_of(&bindings["before_content"])
            .get("password_hash")
            .is_none()
    );
    assert!(
        json_of(&bindings["after_content"])
            .get("password_hash")
            .is_none()
    );
}

#[tokio::test]
async fn a_null_credential_becoming_a_hash_is_a_change() {
    let id = Uuid::new_v4();
    let mut before = user(id);
    before.password_hash = None;
    let mut after = before.clone();
    after.password_hash = Some("hash-after".to_owned());

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[before]])
        .append_query_results([[after]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        ActiveModel {
            id: Unchanged(id),
            name: NotSet,
            email: NotSet,
            password_hash: Set(Some("hash-after".to_owned())),
            age: NotSet,
        }
        .update(&db)
        .await
        .expect("the update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));

    assert_eq!(
        json_of(&bindings["before_content"])["password_hash"],
        json!(REDACTED),
        "None to Some is a change"
    );
    assert_eq!(
        json_of(&bindings["after_content"])["password_hash"],
        json!(REDACTED)
    );
}

#[tokio::test]
async fn a_bulk_write_outside_a_scope_fails_before_touching_the_database() {
    let db = MockDatabase::new(DbBackend::Postgres).into_connection();

    let error = seaorm_auto_audit::delete_many::<Entity, _>(&db, sea_orm::Condition::all())
        .await
        .expect_err("a bulk write outside a scope must fail");

    assert!(error.to_string().contains("no audit scope"), "{error}");
    let log = db.into_transaction_log();
    assert!(log.is_empty(), "no statement should have run");
}

/// The `UPDATE` half of a write, for the interleaving test.
fn update(id: Uuid, name: &str) -> ActiveModel {
    ActiveModel {
        id: Unchanged(id),
        name: Set(name.to_owned()),
        email: NotSet,
        password_hash: NotSet,
        age: NotSet,
    }
}

#[tokio::test]
async fn two_interleaved_writes_to_the_same_row_do_not_share_a_before_state() {
    // Two updates of one row interleaved in a single scope: both `before_save`
    // calls run before either `after_save` (two concurrent futures on one
    // task). The stash is keyed by table and primary key, so the second
    // snapshot overwrites the first. The first `after_save` then consumes the
    // second write's snapshot, and the second fails loudly.
    let id = Uuid::new_v4();
    let first_seen = user(id);
    let mut second_seen = user(id);
    second_seen.name = "Grace".to_owned();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the `SELECT` of the first `before_save`
        .append_query_results([[first_seen]])
        // the `SELECT` of the second `before_save`
        .append_query_results([[second_seen]])
        // the audit row of the first `after_save`
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        before_save::<Entity, _>(update(id, "Ada Lovelace"), &db, false)
            .await
            .expect("the first write reads its before state");
        before_save::<Entity, _>(update(id, "Grace Hopper"), &db, false)
            .await
            .expect("the second write reads its before state");

        let mut first_after = user(id);
        first_after.name = "Ada Lovelace".to_owned();
        after_save::<Entity, _>(first_after, &db, false)
            .await
            .expect("the first `after_save` consumes the parked snapshot");

        let mut second_after = user(id);
        second_after.name = "Grace Hopper".to_owned();
        let error = after_save::<Entity, _>(second_after, &db, false)
            .await
            .expect_err("the second `after_save` has no snapshot left");
        assert!(
            error.to_string().contains("no before-state"),
            "expected the loud no-before-state error, got: {error}"
        );
    })
    .await;

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 3, "two reads and one audit row");

    // The one audit row that was written carries the later snapshot, not the
    // snapshot of the write it describes. Interleaving writes to one row in
    // one scope is the documented limit; sequential writes are unaffected.
    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(json_of(&bindings["before_content"])["name"], json!("Grace"));
    assert_eq!(
        json_of(&bindings["after_content"])["name"],
        json!("Ada Lovelace")
    );
}

#[tokio::test]
async fn an_insert_writes_one_audit_row_on_every_backend() {
    for backend in [DbBackend::Postgres, DbBackend::MySql, DbBackend::Sqlite] {
        let id = Uuid::new_v4();
        let actor = Uuid::new_v4();
        let db = MockDatabase::new(backend)
            .append_query_results([[user(id)], [user(id)]])
            .append_exec_results([
                MockExecResult {
                    rows_affected: 1,
                    ..Default::default()
                },
                MockExecResult {
                    rows_affected: 1,
                    ..Default::default()
                },
            ])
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
            .expect("the insert should succeed");
        })
        .await;

        let log = db.into_transaction_log();
        let bindings = insert_bindings(&audit_statement(&log));
        assert_eq!(
            bindings["auditable_table"],
            Value::String(Some("users".to_owned())),
            "{backend:?}"
        );
        assert_eq!(
            bindings["auditable_id"],
            Value::String(Some(id.to_string())),
            "{backend:?}"
        );
        assert_eq!(
            bindings["action"],
            Value::String(Some("create".to_owned())),
            "{backend:?}"
        );
        assert_eq!(
            bindings["updated_by_id"],
            Value::String(Some(actor.to_string())),
            "{backend:?}"
        );
        assert_eq!(bindings["before_content"], Value::Json(None), "{backend:?}");

        let after = json_of(&bindings["after_content"]);
        assert_eq!(after["name"], json!("Ada"), "{backend:?}");
        assert!(
            after.get("password_hash").is_none(),
            "the credential is never stored on {backend:?}: {after}"
        );
    }
}

#[tokio::test]
async fn update_many_refuses_to_change_a_primary_key() {
    let db = MockDatabase::new(DbBackend::Postgres).into_connection();

    let values = ActiveModel {
        id: Set(Uuid::new_v4()),
        name: Set("Grace".to_owned()),
        email: NotSet,
        password_hash: NotSet,
        age: NotSet,
    };

    let result = scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::update_many::<Entity, _>(&db, sea_orm::Condition::all(), values).await
    })
    .await;

    let Err(DbErr::Custom(message)) = result else {
        panic!("expected the primary key guard to refuse the update");
    };
    assert!(
        message.contains("cannot change the primary key"),
        "expected the guard's error, got: {message}"
    );

    let log = db.into_transaction_log();
    assert!(log.is_empty(), "the guard fires before any statement runs");
}

#[tokio::test]
async fn insert_many_on_mysql_without_keys_names_the_problem() {
    let db = MockDatabase::new(DbBackend::MySql).into_connection();

    let model = ActiveModel {
        id: NotSet,
        name: Set("Ada".to_owned()),
        email: Set(None),
        password_hash: Set(None),
        age: Set(36),
    };

    let result = scope(None, async {
        seaorm_auto_audit::insert_many::<Entity, _, _>(&db, [model]).await
    })
    .await;

    let Err(DbErr::Custom(message)) = result else {
        panic!("expected the missing-key error");
    };
    assert_eq!(
        message,
        "seaorm-auto-audit: MySQL cannot generate primary keys for `users` inside \
         `insert_many` — set the primary key on every model, or insert them one at a \
         time inside an audit scope"
    );

    let log = db.into_transaction_log();
    assert!(log.is_empty(), "the error fires before any statement runs");
}

#[tokio::test]
async fn insert_many_with_no_models_is_a_no_op() {
    for backend in [DbBackend::Postgres, DbBackend::MySql] {
        let db = MockDatabase::new(backend).into_connection();

        let inserted = scope(None, async {
            seaorm_auto_audit::insert_many::<Entity, _, _>(&db, Vec::<ActiveModel>::new()).await
        })
        .await
        .expect("an empty insert should succeed");

        assert!(inserted.is_empty(), "{backend:?}");
        assert!(
            db.into_transaction_log().is_empty(),
            "no statement should run on {backend:?}"
        );
    }
}

#[tokio::test]
async fn empty_insert_many_outside_a_scope_is_a_no_op() {
    for backend in [DbBackend::Postgres, DbBackend::MySql] {
        let db = MockDatabase::new(backend).into_connection();

        let inserted =
            seaorm_auto_audit::insert_many::<Entity, _, _>(&db, Vec::<ActiveModel>::new())
                .await
                .expect("an empty insert outside a scope should succeed");

        assert!(inserted.is_empty(), "{backend:?}");
        assert!(
            db.into_transaction_log().is_empty(),
            "no statement should run on {backend:?}"
        );
    }
}

#[tokio::test]
async fn empty_insert_many_inside_a_suspended_scope_is_a_no_op() {
    for backend in [DbBackend::Postgres, DbBackend::MySql] {
        let db = MockDatabase::new(backend).into_connection();

        let inserted = seaorm_auto_audit::scope_suspended(async {
            seaorm_auto_audit::insert_many::<Entity, _, _>(&db, Vec::<ActiveModel>::new()).await
        })
        .await
        .expect("an empty insert inside a suspended scope should succeed");

        assert!(inserted.is_empty(), "{backend:?}");
        assert!(
            db.into_transaction_log().is_empty(),
            "no statement should run on {backend:?}"
        );
    }
}

#[tokio::test]
async fn insert_many_writes_its_audit_rows_in_one_statement() {
    let ids: Vec<Uuid> = (0..3).map(|_| Uuid::new_v4()).collect();
    let rows: Vec<_> = ids.iter().map(|id| user(*id)).collect();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([rows.clone(), rows])
        .append_exec_results([
            MockExecResult {
                rows_affected: 3,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 3,
                ..Default::default()
            },
        ])
        .into_connection();

    let models: Vec<ActiveModel> = ids
        .iter()
        .map(|id| ActiveModel {
            id: Set(*id),
            name: Set("Ada".to_owned()),
            email: Set(None),
            password_hash: Set(None),
            age: Set(36),
        })
        .collect();

    scope(None, async {
        seaorm_auto_audit::insert_many::<Entity, _, _>(&db, models)
            .await
            .expect("the bulk insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let audit_inserts = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .filter(|statement| statement.sql.contains("audits"))
        .count();
    assert_eq!(audit_inserts, 1, "one audit statement for the whole batch");
}

#[tokio::test]
async fn a_delete_of_a_row_that_is_already_gone_writes_no_audit_row() {
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the `SELECT` in `before_delete` finds nothing
        .append_query_results([Vec::<common::Model>::new()])
        .append_exec_results([MockExecResult {
            rows_affected: 0,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        let result = ActiveModel {
            id: Unchanged(id),
            name: NotSet,
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .delete(&db)
        .await
        .expect("deleting a missing row is not an error");
        assert_eq!(result.rows_affected, 0);
    })
    .await;

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 2, "the read and the delete, nothing else");
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "no audit row for a row that was not there");
}

#[tokio::test]
async fn after_delete_without_before_delete_names_the_missing_step() {
    let db = MockDatabase::new(DbBackend::Postgres).into_connection();

    let am = ActiveModel {
        id: Unchanged(Uuid::new_v4()),
        name: NotSet,
        email: NotSet,
        password_hash: NotSet,
        age: NotSet,
    };

    let error = scope(Some(Uuid::new_v4().into()), async {
        seaorm_auto_audit::after_delete::<Entity, _>(am, &db).await
    })
    .await
    .expect_err("after_delete without before_delete must fail");

    assert!(
        error
            .to_string()
            .contains("did not go through `seaorm_auto_audit::before_delete`"),
        "expected the missing-step error, got: {error}"
    );
}

#[tokio::test]
async fn write_records_with_no_records_runs_no_statement() {
    let db = MockDatabase::new(DbBackend::Postgres).into_connection();

    seaorm_auto_audit::write_records(&db, &[])
        .await
        .expect("writing no records should succeed");

    assert!(db.into_transaction_log().is_empty());
}

#[tokio::test]
async fn suspended_scope_audits_nothing_with_no_scope() {
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope_suspended(async {
        ActiveModel {
            id: Set(id),
            name: Set("Ada".to_owned()),
            email: Set(None),
            password_hash: Set(None),
            age: Set(36),
        }
        .insert(&db)
        .await
        .expect("the insert should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 1, "only the write should happen");
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "no audit row should be written");
}

#[tokio::test]
async fn suspended_scope_update_and_delete_audits_nothing_with_no_scope() {
    let id = Uuid::new_v4();
    let mut after = user(id);
    after.name = "Grace".to_owned();
    after.age = 37;

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_query_results([[after.clone()]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope_suspended(async {
        ActiveModel {
            id: Unchanged(id),
            name: Set("Grace".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: Set(37),
        }
        .update(&db)
        .await
        .expect("the update should succeed");

        ActiveModel {
            id: Unchanged(id),
            name: NotSet,
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .delete(&db)
        .await
        .expect("the delete should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "no audit row should be written");
}

#[tokio::test]
async fn suspended_scope_bulk_wrappers_write_nothing_audited() {
    let id1 = Uuid::new_v4();
    let id2 = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .append_query_results([[user(id1), user(id2)]])
        .into_connection();

    scope_suspended(async {
        let result = seaorm_auto_audit::delete_by_id::<Entity, _, _>(&db, id1)
            .await
            .expect("the delete_by_id should succeed");
        assert_eq!(result.rows_affected, 1);

        let models = vec![
            ActiveModel {
                id: Set(id1),
                name: Set("A".to_owned()),
                email: Set(None),
                password_hash: Set(None),
                age: Set(1),
            },
            ActiveModel {
                id: Set(id2),
                name: Set("B".to_owned()),
                email: Set(None),
                password_hash: Set(None),
                age: Set(2),
            },
        ];
        let inserted = seaorm_auto_audit::insert_many::<Entity, _, _>(&db, models)
            .await
            .expect("the insert_many should succeed");
        assert_eq!(inserted.len(), 2);
    })
    .await;

    let log = db.into_transaction_log();
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "no audit row should be written");
}

#[tokio::test]
async fn suspension_does_not_leak_and_scope_is_required_after() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .into_connection();

    scope_suspended(async {}).await;

    let result = ActiveModel {
        id: Set(id),
        name: Set("Ada".to_owned()),
        email: Set(None),
        password_hash: Set(None),
        age: Set(36),
    }
    .insert(&db)
    .await;

    let Err(DbErr::Custom(message)) = result else {
        panic!("expected the write to fail without a scope");
    };
    assert!(message.contains("no audit scope"));
}

#[tokio::test]
async fn nested_suspension_in_normal_scope_audits_correctly() {
    let id1 = Uuid::new_v4();
    let id2 = Uuid::new_v4();

    let mut after1 = user(id1);
    after1.name = "Grace".to_owned();

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id1)]])
        .append_query_results([[after1.clone()]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .append_query_results([[user(id2)]])
        .append_query_results([[user(id2)]])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        scope_suspended(async {
            ActiveModel {
                id: Unchanged(id1),
                name: Set("Grace".to_owned()),
                email: NotSet,
                password_hash: NotSet,
                age: NotSet,
            }
            .update(&db)
            .await
            .expect("suspended update should succeed");
        })
        .await;

        ActiveModel {
            id: Unchanged(id2),
            name: NotSet,
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .delete(&db)
        .await
        .expect("audited delete should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let audited_count = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .filter(|statement| statement.sql.contains("audits"))
        .count();
    assert_eq!(
        audited_count, 1,
        "only the write after suspension should be audited"
    );
}

#[tokio::test]
async fn write_records_still_writes_inside_scope_suspended() {
    let id = Uuid::new_v4();
    let mut record = seaorm_auto_audit::AuditRecord::new(
        "users".to_owned(),
        seaorm_auto_audit::AuditId::from(id),
        seaorm_auto_audit::AuditAction::Create,
    );
    record.before_content = None;
    record.after_content = Some(serde_json::json!({"id": id.to_string()}));

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope_suspended(async {
        write_records(&db, &[record])
            .await
            .expect("write_records should succeed inside suspended scope");
    })
    .await;

    let log = db.into_transaction_log();
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(
        audited,
        "write_records should still write inside scope_suspended"
    );
}

#[tokio::test]
async fn update_many_records_a_delete_for_a_row_that_vanishes_mid_update() {
    // The before-read sees the row and the update reports success, but the
    // read-back by primary key finds nothing: the row stopped existing as
    // part of the update (a trigger, a cascade, a racing delete). The audit
    // trail records what was there, as a delete.
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the before-read
        .append_query_results([[user(id)]])
        // the read-back, after the update: the row is gone
        .append_query_results([Vec::<common::Model>::new()])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    let values = ActiveModel {
        id: NotSet,
        name: Set("Grace".to_owned()),
        email: NotSet,
        password_hash: NotSet,
        age: NotSet,
    };

    scope(None, async {
        seaorm_auto_audit::update_many::<Entity, _>(&db, sea_orm::Condition::all(), values)
            .await
            .expect("the bulk update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let bindings = insert_bindings(&audit_statement(&log));
    assert_eq!(bindings["action"], Value::String(Some("delete".to_owned())));
    assert_eq!(
        bindings["auditable_id"],
        Value::String(Some(id.to_string()))
    );
    assert_eq!(bindings["after_content"], Value::Json(None));

    let before = json_of(&bindings["before_content"]);
    assert_eq!(before["name"], json!("Ada"));
    assert!(before.get("password_hash").is_none());
}

#[tokio::test]
async fn a_write_without_a_primary_key_names_the_problem() {
    let db = MockDatabase::new(DbBackend::Postgres).into_connection();

    let am = ActiveModel {
        id: NotSet,
        name: Set("Ada".to_owned()),
        email: NotSet,
        password_hash: NotSet,
        age: NotSet,
    };

    let error = scope(Some(Uuid::new_v4().into()), async {
        before_save::<Entity, _>(am, &db, false).await
    })
    .await
    .expect_err("a write without a primary key must fail");

    assert!(
        error
            .to_string()
            .contains("was written without a primary key"),
        "expected the missing-key error, got: {error}"
    );
}

#[tokio::test]
async fn an_update_of_a_row_that_is_already_gone_writes_no_audit_row() {
    // The before-read finds nothing, so the stash parks Missing. The update
    // itself then fails the way SeaORM reports a missing row, before any
    // audit row could be written.
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the `SELECT` in `before_save` finds nothing
        .append_query_results([Vec::<common::Model>::new()])
        // the `UPDATE ... RETURNING` finds nothing either
        .append_query_results([Vec::<common::Model>::new()])
        .into_connection();

    let result = scope(Some(Uuid::new_v4().into()), async {
        ActiveModel {
            id: Unchanged(id),
            name: Set("Grace".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: NotSet,
        }
        .update(&db)
        .await
    })
    .await;

    let Err(error) = result else {
        panic!("expected the update of a missing row to fail");
    };
    assert!(
        error.to_string().contains("records are updated"),
        "expected SeaORM's no-records-updated error, got: {error}"
    );

    let log = db.into_transaction_log();
    assert_eq!(log.len(), 2, "the read and the attempted update");
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "no audit row for a row that was not there");
}

#[tokio::test]
async fn an_update_that_changes_nothing_writes_no_audit_row() {
    // Every column is set to the value it already has. The update runs, but
    // the reconciled pair is empty, so no audit row follows it.
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the `SELECT` in `before_save`
        .append_query_results([[user(id)]])
        // the `UPDATE ... RETURNING` hands back the same row
        .append_query_results([[user(id)]])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        ActiveModel {
            id: Unchanged(id),
            name: Set("Ada".to_owned()),
            email: NotSet,
            password_hash: NotSet,
            age: Set(36),
        }
        .update(&db)
        .await
        .expect("the update should succeed");
    })
    .await;

    let log = db.into_transaction_log();
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "a no-change update writes no audit row");
}

#[tokio::test]
async fn a_hook_create_inside_scope_comment_stamps_the_comment() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        scope_comment("subscription sync", async {
            ActiveModel {
                id: Set(id),
                name: Set("Ada".to_owned()),
                email: Set(None),
                password_hash: Set(None),
                age: Set(36),
            }
            .insert(&db)
            .await
            .expect("the insert should succeed");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        Value::String(Some("subscription sync".to_owned()))
    );
}

#[tokio::test]
async fn a_hook_update_inside_scope_comment_stamps_the_comment() {
    let id = Uuid::new_v4();
    let mut after = user(id);
    after.name = "Grace".to_owned();
    after.age = 37;

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_query_results([[after.clone()]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        scope_comment("name change", async {
            ActiveModel {
                id: Unchanged(id),
                name: Set("Grace".to_owned()),
                email: NotSet,
                password_hash: NotSet,
                age: Set(37),
            }
            .update(&db)
            .await
            .expect("the update should succeed");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        Value::String(Some("name change".to_owned()))
    );
}

#[tokio::test]
async fn a_hook_delete_inside_scope_comment_stamps_the_comment() {
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        scope_comment("account removed", async {
            ActiveModel {
                id: Unchanged(id),
                name: NotSet,
                email: NotSet,
                password_hash: NotSet,
                age: NotSet,
            }
            .delete(&db)
            .await
            .expect("the delete should succeed");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        Value::String(Some("account removed".to_owned()))
    );
}

#[tokio::test]
async fn insert_many_inside_scope_comment_stamps_the_comment() {
    let ids: Vec<Uuid> = (0..2).map(|_| Uuid::new_v4()).collect();
    let rows: Vec<_> = ids.iter().map(|id| user(*id)).collect();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([rows.clone(), rows])
        .append_exec_results([
            MockExecResult {
                rows_affected: 2,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 2,
                ..Default::default()
            },
        ])
        .into_connection();

    let models: Vec<ActiveModel> = ids
        .iter()
        .map(|id| ActiveModel {
            id: Set(*id),
            name: Set("Ada".to_owned()),
            email: Set(None),
            password_hash: Set(None),
            age: Set(36),
        })
        .collect();

    scope(None, async {
        scope_comment("bulk import", async {
            seaorm_auto_audit::insert_many::<Entity, _, _>(&db, models)
                .await
                .expect("the bulk insert should succeed");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        Value::String(Some("bulk import".to_owned()))
    );
}

#[tokio::test]
async fn update_many_inside_scope_comment_stamps_the_comment() {
    let id = Uuid::new_v4();
    let mut after = user(id);
    after.name = "Grace".to_owned();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the before-read
        .append_query_results([[user(id)]])
        // the read-back after the update
        .append_query_results([[after]])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    let values = ActiveModel {
        id: NotSet,
        name: Set("Grace".to_owned()),
        email: NotSet,
        password_hash: NotSet,
        age: NotSet,
    };

    scope(None, async {
        scope_comment("bulk rename", async {
            seaorm_auto_audit::update_many::<Entity, _>(&db, sea_orm::Condition::all(), values)
                .await
                .expect("the bulk update should succeed");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        Value::String(Some("bulk rename".to_owned()))
    );
}

#[tokio::test]
async fn delete_many_inside_scope_comment_stamps_the_comment() {
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the before-read
        .append_query_results([[user(id)]])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    scope(None, async {
        scope_comment("bulk purge", async {
            seaorm_auto_audit::delete_many::<Entity, _>(&db, sea_orm::Condition::all())
                .await
                .expect("the bulk delete should succeed");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        Value::String(Some("bulk purge".to_owned()))
    );
}

#[tokio::test]
async fn delete_by_id_inside_scope_comment_stamps_the_comment() {
    let id = Uuid::new_v4();

    let db = MockDatabase::new(DbBackend::Postgres)
        // the before-read
        .append_query_results([[user(id)]])
        .append_exec_results([
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
            MockExecResult {
                rows_affected: 1,
                ..Default::default()
            },
        ])
        .into_connection();

    scope(None, async {
        scope_comment("targeted delete", async {
            seaorm_auto_audit::delete_by_id::<Entity, _, _>(&db, id)
                .await
                .expect("the delete_by_id should succeed");
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(
        bindings["comment"],
        Value::String(Some("targeted delete".to_owned()))
    );
}

#[tokio::test]
async fn nested_scope_comment_wrappers_use_the_innermost_comment() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        scope_comment("outer", async {
            scope_comment("inner", async {
                ActiveModel {
                    id: Set(id),
                    name: Set("Ada".to_owned()),
                    email: Set(None),
                    password_hash: Set(None),
                    age: Set(36),
                }
                .insert(&db)
                .await
                .expect("the insert should succeed");
            })
            .await;
        })
        .await;
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(bindings["comment"], Value::String(Some("inner".to_owned())));
}

#[tokio::test]
async fn scope_comment_inside_scope_suspended_writes_no_rows() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope_suspended(async {
        scope_comment("should not appear", async {
            ActiveModel {
                id: Set(id),
                name: Set("Ada".to_owned()),
                email: Set(None),
                password_hash: Set(None),
                age: Set(36),
            }
            .insert(&db)
            .await
            .expect("the insert should succeed");
        })
        .await;
    })
    .await;

    let log = db.into_transaction_log();
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "no audit row should be written");
}

#[tokio::test]
async fn scope_suspended_inside_scope_comment_writes_no_rows() {
    let id = Uuid::new_v4();
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_query_results([[user(id)]])
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    scope(Some(Uuid::new_v4().into()), async {
        scope_comment("should not appear", async {
            scope_suspended(async {
                ActiveModel {
                    id: Set(id),
                    name: Set("Ada".to_owned()),
                    email: Set(None),
                    password_hash: Set(None),
                    age: Set(36),
                }
                .insert(&db)
                .await
                .expect("the insert should succeed");
            })
            .await;
        })
        .await;
    })
    .await;

    let log = db.into_transaction_log();
    let audited = log
        .iter()
        .flat_map(|transaction| transaction.statements().iter())
        .any(|statement| statement.sql.contains("audits"));
    assert!(!audited, "no audit row should be written");
}

#[tokio::test]
async fn write_record_inside_scope_comment_keeps_the_record_as_built() {
    let db = MockDatabase::new(DbBackend::Postgres)
        .append_exec_results([MockExecResult {
            rows_affected: 1,
            ..Default::default()
        }])
        .into_connection();

    let mut record = seaorm_auto_audit::AuditRecord::new(
        "users",
        Uuid::new_v4(),
        seaorm_auto_audit::AuditAction::Update,
    );
    record.after_content = Some(json!({"name": "Grace"}));

    scope_comment("should not leak", async {
        seaorm_auto_audit::write_record(&db, record)
            .await
            .expect("the record should be written");
    })
    .await;

    let bindings = insert_bindings(&audit_statement(&db.into_transaction_log()));
    assert_eq!(bindings["comment"], Value::String(None));
}

//! The audit trail against a real SQLite.
//!
//! These tests always run: without `SQLITE_DATABASE_URL` they use a temporary
//! file, so the suite does not need a database server.

mod common;

use std::sync::OnceLock;

use sea_orm::{
    ColumnTrait, ConnectionTrait, Database, DatabaseConnection, EntityTrait, QueryFilter,
    TransactionTrait,
};
use seaorm_auto_audit::Audits;
use tokio::sync::OnceCell;
use uuid::Uuid;

/// The DDL of the uuid-keyed audited table.
const USERS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT,
    password_hash TEXT,
    age INTEGER NOT NULL
);
"#;

/// The DDL of the integer-keyed audited table.
const INTEGER_USERS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS integer_users (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT,
    password_hash TEXT,
    age INTEGER NOT NULL
);
"#;

/// The DDL of the string-keyed audited table.
const STRING_USERS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS string_users (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT,
    password_hash TEXT,
    age INTEGER NOT NULL
);
"#;

/// The DDL of the upsert/save_many test table (has a treated column).
const UPSERT_USERS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS upsert_users (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT,
    password_hash TEXT,
    age INTEGER NOT NULL,
    token TEXT
);
"#;

/// The DDL of the create-only subset test table.
const CREATE_ONLY_USERS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS create_only_users (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    email TEXT,
    password_hash TEXT,
    age INTEGER NOT NULL
);
"#;

/// The DDL of the audit table, the same file the crate ships.
const AUDITS_DDL: &str = include_str!("../sql/setup.sqlite.sql");

/// A file-backed temporary database.
///
/// Every connection to `sqlite::memory:` is a separate database, so the
/// schema created on the first connection would be invisible to the rest.
/// A temp file keeps every connection on the same database and is removed
/// when the process ends.
static TEMP: OnceLock<tempfile::NamedTempFile> = OnceLock::new();

fn database_url() -> String {
    if let Ok(url) = std::env::var("SQLITE_DATABASE_URL") {
        return url;
    }
    let file = TEMP.get_or_init(|| {
        tempfile::Builder::new()
            .prefix("seaorm-auto-audit-")
            .suffix(".sqlite")
            .tempfile()
            .expect("the temporary database should be creatable")
    });
    format!("sqlite://{}", file.path().display())
}

static DB: OnceCell<DatabaseConnection> = OnceCell::const_new();

/// A connection to the test database, with the schema in place.
async fn database() -> Option<DatabaseConnection> {
    let db = DB
        .get_or_init(|| async {
            let url = database_url();
            let mut options = sea_orm::ConnectOptions::new(url);
            options.max_connections(1);
            let db = Database::connect(options)
                .await
                .expect("the test database should be reachable");
            db.execute_unprepared("PRAGMA busy_timeout = 30000;")
                .await
                .expect("the busy timeout should be set");
            db.execute_unprepared("PRAGMA journal_mode = WAL;")
                .await
                .expect("WAL mode should be set");
            apply(&db, USERS_DDL).await;
            apply(&db, INTEGER_USERS_DDL).await;
            apply(&db, STRING_USERS_DDL).await;
            apply(&db, AUDITS_DDL).await;
            db
        })
        .await
        .clone();
    Some(db)
}

/// Run a DDL script, statement by statement.
async fn apply(db: &DatabaseConnection, ddl: &str) {
    let script = ddl
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");

    for statement in script.split(';') {
        let statement = statement.trim();
        if statement.is_empty() {
            continue;
        }
        db.execute_unprepared(statement)
            .await
            .unwrap_or_else(|error| panic!("`{statement}` failed: {error}"));
    }
}

/// The audit rows of one row of the audited table.
async fn audits_of<D: std::fmt::Display>(
    db: &DatabaseConnection,
    id: &D,
) -> Vec<seaorm_auto_audit::audits::Model> {
    Audits::find()
        .filter(seaorm_auto_audit::audits::Column::AuditableId.eq(id.to_string()))
        .all(db)
        .await
        .expect("the audit rows should be readable")
}

common::real_database_suite!(uuid_keys, common::Entity, Uuid);
common::real_database_suite!(integer_keys, common::integer_key::Entity, i64);
// No unsigned_keys suite in this file: sqlx-sqlite cannot bind a u64 at
// all ("u64 unsupported by sqlx-sqlite"), so a u64-keyed table cannot be
// written through this driver. The suite runs on MySQL, whose driver binds
// u64 to BIGINT UNSIGNED.
common::real_database_suite!(string_keys, common::string_key::Entity, String);

#[tokio::test]
async fn the_shipped_audits_default_created_at_round_trips_through_the_entity() {
    let Some(db) = database().await else {
        return;
    };

    let id = Uuid::now_v7();
    // Insert through the entity without supplying created_at, so the table
    // default supplies it. This proves the shipped script's default is a value
    // the entity can parse back.
    let model = seaorm_auto_audit::audits::ActiveModel {
        id: sea_orm::ActiveValue::Set(id),
        created_at: sea_orm::ActiveValue::NotSet,
        auditable_table: sea_orm::ActiveValue::Set("users".to_owned()),
        auditable_id: sea_orm::ActiveValue::Set("probe-created-at-default".to_owned()),
        action: sea_orm::ActiveValue::Set("create".to_owned()),
        before_content: sea_orm::ActiveValue::NotSet,
        after_content: sea_orm::ActiveValue::NotSet,
        updated_by_id: sea_orm::ActiveValue::NotSet,
        ip_address: sea_orm::ActiveValue::NotSet,
        url: sea_orm::ActiveValue::NotSet,
        user_agent: sea_orm::ActiveValue::NotSet,
        comment: sea_orm::ActiveValue::NotSet,
    };
    Audits::insert(model)
        .exec(&db)
        .await
        .expect("the insert using the default created_at should succeed");

    let row = Audits::find()
        .filter(seaorm_auto_audit::audits::Column::AuditableId.eq("probe-created-at-default"))
        .one(&db)
        .await
        .expect("the row should load through the entity")
        .expect("the inserted row should exist");

    // The default is an RFC 3339 UTC timestamp with an explicit offset; it must
    // round-trip.
    let rendered = row.created_at.to_rfc3339();
    let round_tripped = chrono::DateTime::parse_from_rfc3339(&rendered)
        .expect("the stored created_at should round-trip as RFC3339");
    assert_eq!(round_tripped, row.created_at);
    assert!(
        rendered.ends_with("+00:00"),
        "the default should carry an explicit UTC offset, got {rendered}"
    );
}

mod upsert_case {
    use sea_orm::entity::prelude::*;
    use seaorm_auto_audit::ValueTreatment;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "upsert_users")]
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
        #[sea_orm(column_type = "Text", nullable)]
        pub token: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    seaorm_auto_audit::impl_audit_hooks!(Entity, ActiveModel);

    impl seaorm_auto_audit::Auditable for Entity {
        fn redacted_columns() -> &'static [&'static str] {
            &["password_hash"]
        }

        fn modified_columns() -> &'static [(&'static str, ValueTreatment)] {
            &[(
                "token",
                ValueTreatment::Mask {
                    keep_start: 2,
                    keep_end: 2,
                },
            )]
        }
    }
}

mod create_only_case {
    use sea_orm::entity::prelude::*;
    use seaorm_auto_audit::AuditAction;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "create_only_users")]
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

        fn audited_actions() -> &'static [AuditAction] {
            &[AuditAction::Create]
        }
    }
}

mod save_many_case {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

    #[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
    #[sea_orm(table_name = "save_many_users")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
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
    }
}

const SAVE_MANY_USERS_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS save_many_users (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    email TEXT,
    password_hash TEXT,
    age INTEGER NOT NULL
);
"#;

#[tokio::test]
async fn audited_upsert_classifies_mixed_batch_by_reads() {
    let Some(db) = database().await else {
        return;
    };
    apply(&db, UPSERT_USERS_DDL).await;

    let existing_changed = Uuid::new_v4();
    let existing_same = Uuid::new_v4();
    let created = Uuid::new_v4();
    let actor = Uuid::new_v4();

    // Seed two existing rows.
    let txn = db.begin().await.expect("begin");
    seaorm_auto_audit::scope(Some(actor.into()), async {
        seaorm_auto_audit::insert_many::<upsert_case::Entity, _, _>(
            &txn,
            [
                upsert_case::ActiveModel {
                    id: sea_orm::ActiveValue::Set(existing_changed),
                    name: sea_orm::ActiveValue::Set("Ada".to_owned()),
                    email: sea_orm::ActiveValue::Set(Some("ada@example.com".to_owned())),
                    password_hash: sea_orm::ActiveValue::Set(Some("hash-before".to_owned())),
                    age: sea_orm::ActiveValue::Set(36),
                    token: sea_orm::ActiveValue::Set(Some("secret-token-old".to_owned())),
                },
                upsert_case::ActiveModel {
                    id: sea_orm::ActiveValue::Set(existing_same),
                    name: sea_orm::ActiveValue::Set("Same".to_owned()),
                    email: sea_orm::ActiveValue::Set(None),
                    password_hash: sea_orm::ActiveValue::Set(Some("same-hash".to_owned())),
                    age: sea_orm::ActiveValue::Set(10),
                    token: sea_orm::ActiveValue::Set(Some("same-token-value".to_owned())),
                },
            ],
        )
        .await
        .expect("seed insert");
    })
    .await;
    txn.commit().await.expect("commit seed");

    // Upsert: one new, one changed, one identical.
    let txn = db.begin().await.expect("begin");
    let out = seaorm_auto_audit::scope(Some(actor.into()), async {
        seaorm_auto_audit::audited_upsert::<upsert_case::Entity, _>(
            &txn,
            vec![
                upsert_case::Model {
                    id: created,
                    name: "New".to_owned(),
                    email: Some("new@example.com".to_owned()),
                    password_hash: Some("new-hash".to_owned()),
                    age: 1,
                    token: Some("new-token-value".to_owned()),
                },
                upsert_case::Model {
                    id: existing_changed,
                    name: "Grace".to_owned(),
                    email: Some("grace@example.com".to_owned()),
                    password_hash: Some("hash-after".to_owned()),
                    age: 36, // unchanged
                    token: Some("secret-token-new".to_owned()),
                },
                upsert_case::Model {
                    id: existing_same,
                    name: "Same".to_owned(),
                    email: None,
                    password_hash: Some("same-hash".to_owned()),
                    age: 10,
                    token: Some("same-token-value".to_owned()),
                },
            ],
        )
        .await
        .expect("upsert")
    })
    .await;
    txn.commit().await.expect("commit upsert");

    assert_eq!(out.len(), 3, "returns the after-read models for the batch");

    let created_audits = audits_of(&db, &created).await;
    assert_eq!(created_audits.len(), 1);
    let create = &created_audits[0];
    assert_eq!(create.action, "create");
    let after = create.after_content.as_ref().expect("after");
    assert_eq!(after["name"], serde_json::json!("New"));
    assert!(
        after.get("password_hash").is_none(),
        "redacted column dropped on create: {after}"
    );
    assert_eq!(
        after["token"],
        serde_json::json!("ne***ue"),
        "treated column masked on create: {after}"
    );

    let changed_audits = audits_of(&db, &existing_changed).await;
    let updates: Vec<_> = changed_audits
        .iter()
        .filter(|a| a.action == "update")
        .collect();
    assert_eq!(updates.len(), 1, "one update audit row");
    let update = updates[0];
    let before = update.before_content.as_ref().expect("before");
    let after = update.after_content.as_ref().expect("after");
    // changed-columns-only
    assert_eq!(after["name"], serde_json::json!("Grace"));
    assert_eq!(before["name"], serde_json::json!("Ada"));
    assert!(
        before.get("age").is_none(),
        "unchanged column omitted: {before}"
    );
    assert!(
        after.get("age").is_none(),
        "unchanged column omitted: {after}"
    );
    // redacted column changed => marker on both sides, never the hash
    assert_eq!(
        before["password_hash"],
        serde_json::json!(seaorm_auto_audit::REDACTED)
    );
    assert_eq!(
        after["password_hash"],
        serde_json::json!(seaorm_auto_audit::REDACTED)
    );
    let stored = format!("{before}{after}");
    assert!(!stored.contains("hash-before") && !stored.contains("hash-after"));
    // treated column changed => masked on both sides
    assert_eq!(before["token"], serde_json::json!("se***ld"));
    assert_eq!(after["token"], serde_json::json!("se***ew"));

    let same_audits = audits_of(&db, &existing_same).await;
    let updates: Vec<_> = same_audits
        .iter()
        .filter(|a| a.action == "update")
        .collect();
    assert_eq!(updates.len(), 0, "unchanged row writes no audit row");
    assert_eq!(same_audits.len(), 1, "only the seed create");
}

#[tokio::test]
async fn audited_save_many_classifies_mixed_batch() {
    let Some(db) = database().await else {
        return;
    };
    apply(&db, SAVE_MANY_USERS_DDL).await;

    let actor = Uuid::new_v4();

    // Seed one existing row (id will be 1 after insert on fresh table, but be explicit by reading back).
    let txn = db.begin().await.expect("begin");
    let seeded = seaorm_auto_audit::scope(Some(actor.into()), async {
        seaorm_auto_audit::insert_many::<save_many_case::Entity, _, _>(
            &txn,
            [save_many_case::ActiveModel {
                id: sea_orm::ActiveValue::Set(100_001),
                name: sea_orm::ActiveValue::Set("Ada".to_owned()),
                email: sea_orm::ActiveValue::Set(None),
                password_hash: sea_orm::ActiveValue::Set(Some("hash-before".to_owned())),
                age: sea_orm::ActiveValue::Set(36),
            }],
        )
        .await
        .expect("seed")
    })
    .await;
    txn.commit().await.expect("commit");
    assert_eq!(seeded.len(), 1);

    let txn = db.begin().await.expect("begin");
    let out = seaorm_auto_audit::scope(Some(actor.into()), async {
        seaorm_auto_audit::audited_save_many::<save_many_case::Entity, _>(
            &txn,
            vec![
                // unset key => insert/create
                save_many_case::ActiveModel {
                    id: sea_orm::ActiveValue::NotSet,
                    name: sea_orm::ActiveValue::Set("New".to_owned()),
                    email: sea_orm::ActiveValue::Set(None),
                    password_hash: sea_orm::ActiveValue::Set(Some("new-hash".to_owned())),
                    age: sea_orm::ActiveValue::Set(1),
                },
                // set key, existing row => update
                save_many_case::ActiveModel {
                    id: sea_orm::ActiveValue::Set(100_001),
                    name: sea_orm::ActiveValue::Set("Grace".to_owned()),
                    email: sea_orm::ActiveValue::Set(None),
                    password_hash: sea_orm::ActiveValue::Set(Some("hash-after".to_owned())),
                    age: sea_orm::ActiveValue::Set(37),
                },
                // set key, missing row => create by classification
                save_many_case::ActiveModel {
                    id: sea_orm::ActiveValue::Set(100_099),
                    name: sea_orm::ActiveValue::Set("Missing".to_owned()),
                    email: sea_orm::ActiveValue::Set(None),
                    password_hash: sea_orm::ActiveValue::Set(Some("missing-hash".to_owned())),
                    age: sea_orm::ActiveValue::Set(2),
                },
            ],
        )
        .await
        .expect("save_many")
    })
    .await;
    txn.commit().await.expect("commit");

    assert_eq!(out.len(), 3);

    // The unset-key insert got an auto id; find it by name.
    let new_model = out.iter().find(|m| m.name == "New").expect("new row");
    let new_audits = audits_of(&db, &new_model.id).await;
    assert_eq!(new_audits.len(), 1);
    assert_eq!(new_audits[0].action, "create");

    let updated_audits = audits_of(&db, &100_001i32).await;
    let updates: Vec<_> = updated_audits
        .iter()
        .filter(|a| a.action == "update")
        .collect();
    assert_eq!(updates.len(), 1, "existing row updated");
    let after = updates[0].after_content.as_ref().expect("after");
    assert_eq!(after["name"], serde_json::json!("Grace"));

    let missing_audits = audits_of(&db, &100_099i32).await;
    assert_eq!(missing_audits.len(), 1);
    assert_eq!(
        missing_audits[0].action, "create",
        "missing set-key classified as create"
    );
}

#[tokio::test]
async fn audited_upsert_and_save_many_empty_batches_return_empty_outside_scope() {
    let Some(db) = database().await else {
        return;
    };

    let upsert_out = seaorm_auto_audit::audited_upsert::<common::Entity, _>(&db, vec![])
        .await
        .expect("empty upsert");
    assert!(upsert_out.is_empty());

    let save_out = seaorm_auto_audit::audited_save_many::<common::Entity, _>(&db, vec![])
        .await
        .expect("empty save_many");
    assert!(save_out.is_empty());
}

#[tokio::test]
async fn audited_upsert_and_save_many_are_silenced_by_suspension() {
    let Some(db) = database().await else {
        return;
    };
    apply(&db, UPSERT_USERS_DDL).await;
    apply(&db, SAVE_MANY_USERS_DDL).await;

    let actor = Uuid::new_v4();
    let id = Uuid::new_v4();

    // Seed a row for the upsert.
    let txn = db.begin().await.expect("begin");
    seaorm_auto_audit::scope(Some(actor.into()), async {
        seaorm_auto_audit::insert_many::<upsert_case::Entity, _, _>(
            &txn,
            [upsert_case::ActiveModel {
                id: sea_orm::ActiveValue::Set(id),
                name: sea_orm::ActiveValue::Set("Ada".to_owned()),
                email: sea_orm::ActiveValue::Set(None),
                password_hash: sea_orm::ActiveValue::Set(None),
                age: sea_orm::ActiveValue::Set(36),
                token: sea_orm::ActiveValue::Set(None),
            }],
        )
        .await
        .expect("seed");
    })
    .await;
    txn.commit().await.expect("commit");

    // Upsert under suspension: writes data, no audit.
    let txn = db.begin().await.expect("begin");
    seaorm_auto_audit::scope_suspended(async {
        let out = seaorm_auto_audit::audited_upsert::<upsert_case::Entity, _>(
            &txn,
            vec![upsert_case::Model {
                id,
                name: "Grace".to_owned(),
                email: None,
                password_hash: None,
                age: 37,
                token: None,
            }],
        )
        .await
        .expect("upsert");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].name, "Grace");
    })
    .await;
    txn.commit().await.expect("commit");

    let audits = audits_of(&db, &id).await;
    let updates: Vec<_> = audits.iter().filter(|a| a.action == "update").collect();
    assert_eq!(updates.len(), 0, "suspended upsert wrote no audit row");

    // save_many under suspension.
    let txn = db.begin().await.expect("begin");
    seaorm_auto_audit::scope_suspended(async {
        let out = seaorm_auto_audit::audited_save_many::<save_many_case::Entity, _>(
            &txn,
            vec![save_many_case::ActiveModel {
                id: sea_orm::ActiveValue::Set(200_001),
                name: sea_orm::ActiveValue::Set("Silent".to_owned()),
                email: sea_orm::ActiveValue::Set(None),
                password_hash: sea_orm::ActiveValue::Set(None),
                age: sea_orm::ActiveValue::Set(1),
            }],
        )
        .await
        .expect("save_many");
        assert_eq!(out.len(), 1);
    })
    .await;
    txn.commit().await.expect("commit");
    let audits = audits_of(&db, &200_001i32).await;
    assert!(audits.is_empty(), "suspended save_many wrote no audit row");

    // Confirm data was actually written.
    let row = upsert_case::Entity::find_by_id(id)
        .one(&db)
        .await
        .expect("read")
        .expect("row exists");
    assert_eq!(row.name, "Grace");
}

#[tokio::test]
async fn audited_upsert_subset_gates_per_row() {
    let Some(db) = database().await else {
        return;
    };
    apply(&db, CREATE_ONLY_USERS_DDL).await;

    let existing = Uuid::new_v4();
    let created = Uuid::new_v4();
    let actor = Uuid::new_v4();

    // Seed existing row (audited as create because entity audits Create).
    let txn = db.begin().await.expect("begin");
    seaorm_auto_audit::scope(Some(actor.into()), async {
        seaorm_auto_audit::insert_many::<create_only_case::Entity, _, _>(
            &txn,
            [create_only_case::ActiveModel {
                id: sea_orm::ActiveValue::Set(existing),
                name: sea_orm::ActiveValue::Set("Ada".to_owned()),
                email: sea_orm::ActiveValue::Set(None),
                password_hash: sea_orm::ActiveValue::Set(None),
                age: sea_orm::ActiveValue::Set(36),
            }],
        )
        .await
        .expect("seed");
    })
    .await;
    txn.commit().await.expect("commit");

    // Upsert: one create, one update. Only the create should be recorded.
    let txn = db.begin().await.expect("begin");
    seaorm_auto_audit::scope(Some(actor.into()), async {
        seaorm_auto_audit::audited_upsert::<create_only_case::Entity, _>(
            &txn,
            vec![
                create_only_case::Model {
                    id: created,
                    name: "New".to_owned(),
                    email: None,
                    password_hash: None,
                    age: 1,
                },
                create_only_case::Model {
                    id: existing,
                    name: "Grace".to_owned(),
                    email: None,
                    password_hash: None,
                    age: 37,
                },
            ],
        )
        .await
        .expect("upsert");
    })
    .await;
    txn.commit().await.expect("commit");

    let created_audits = audits_of(&db, &created).await;
    assert_eq!(created_audits.len(), 1);
    assert_eq!(created_audits[0].action, "create");

    let existing_audits = audits_of(&db, &existing).await;
    // only the seed create, no update
    assert_eq!(existing_audits.len(), 1);
    assert_eq!(existing_audits[0].action, "create");
}

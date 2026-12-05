//! The SeaORM migration against a real SQLite database.
//!
//! These tests only compile with the `migration` feature enabled.

#![cfg(feature = "migration")]

use sea_orm::{ActiveModelTrait, ConnectionTrait, Database, DatabaseConnection, EntityTrait, Set};
use sea_orm_migration::{MigrationTrait, SchemaManager};
use seaorm_auto_audit::{Audits, PrunePolicy};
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

mod common {
    use sea_orm::entity::prelude::*;
    use serde::{Deserialize, Serialize};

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
    }
}

async fn sqlite_db() -> DatabaseConnection {
    let file = tempfile::Builder::new()
        .prefix("seaorm-auto-audit-migration-")
        .suffix(".sqlite")
        .tempfile()
        .expect("the temporary database should be creatable");
    let url = format!("sqlite://{}", file.path().display());
    // Leak the file handle so the DB lives for the connection lifetime in this test.
    std::mem::forget(file);
    Database::connect(&url)
        .await
        .expect("the test database should be reachable")
}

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

#[tokio::test]
async fn migration_up_supports_hook_write_and_prune_then_down_drops_table() {
    let db = sqlite_db().await;
    apply(&db, USERS_DDL).await;

    let schema = SchemaManager::new(&db);

    // up
    seaorm_auto_audit::migration::Migration
        .up(&schema)
        .await
        .expect("migration up should succeed");

    // A hook write through the entity should land in the migrated audits table.
    let id = Uuid::new_v4();
    seaorm_auto_audit::scope(Some("actor-1".to_owned().into()), async {
        common::ActiveModel {
            id: Set(id),
            name: Set("Ada".to_owned()),
            email: Set(Some("ada@example.com".to_owned())),
            password_hash: Set(Some("secret".to_owned())),
            age: Set(36),
        }
        .insert(&db)
        .await
        .expect("insert should succeed");
    })
    .await;

    let audits = Audits::find()
        .all(&db)
        .await
        .expect("audit rows should be readable");
    assert_eq!(audits.len(), 1);
    let audit = &audits[0];
    assert_eq!(audit.auditable_table, "users");
    assert_eq!(audit.auditable_id, id.to_string());
    assert_eq!(audit.action, "create");
    assert_eq!(audit.updated_by_id.as_deref(), Some("actor-1"));
    // redaction applied through the hook path: on a create the redacted
    // column is dropped from the snapshot outright (no before to compare).
    let after = audit.after_content.as_ref().expect("create has after");
    assert!(
        after.get("password_hash").is_none(),
        "redacted column should be dropped from a create snapshot: {after}"
    );
    assert_eq!(after["name"], "Ada");

    // prune should work against the migrated table
    let policy = PrunePolicy {
        keep_latest: Some(0),
        older_than: None,
    };
    let counts = seaorm_auto_audit::prune_count(&db, &policy)
        .await
        .expect("prune_count should succeed");
    assert_eq!(counts.total, 1);

    let deleted = seaorm_auto_audit::prune(&db, &policy, seaorm_auto_audit::PruneMode::Delete)
        .await
        .expect("prune should succeed");
    assert_eq!(deleted.len(), 1);

    let remaining = Audits::find().all(&db).await.expect("readable");
    assert!(remaining.is_empty());

    // down
    seaorm_auto_audit::migration::Migration
        .down(&schema)
        .await
        .expect("migration down should succeed");

    let exists = schema
        .has_table("audits")
        .await
        .expect("has_table should work");
    assert!(!exists, "audits table should be gone after down");
}

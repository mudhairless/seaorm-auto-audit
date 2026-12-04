//! The audit trail against a real SQLite.
//!
//! These tests always run: without `SQLITE_DATABASE_URL` they use a temporary
//! file, so the suite does not need a database server.

mod common;

use std::sync::OnceLock;

use sea_orm::{
    ColumnTrait, ConnectionTrait, Database, DatabaseConnection, EntityTrait, QueryFilter,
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

/// The DDL of the audit table, the same file the crate ships.
const AUDITS_DDL: &str = include_str!("../sql/setup.sqlite.sql");

/// The schema is created once per test run.
static SETUP: OnceCell<()> = OnceCell::const_new();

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

/// A connection to the test database, with the schema in place.
async fn database() -> Option<DatabaseConnection> {
    let url = database_url();
    let db = Database::connect(&url)
        .await
        .expect("the test database should be reachable");

    SETUP
        .get_or_init(|| async {
            apply(&db, USERS_DDL).await;
            apply(&db, INTEGER_USERS_DDL).await;
            apply(&db, STRING_USERS_DDL).await;
            apply(&db, AUDITS_DDL).await;
        })
        .await;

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

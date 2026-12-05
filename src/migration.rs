//! A SeaORM migration that creates the `audits` table.
//!
//! This is an alternative to applying the SQL scripts shipped in `sql/`.
//! Enable the `migration` feature and register [`Migration`] in your own
//! migrator:
//!
//! ```ignore
//! use sea_orm_migration::prelude::*;
//!
//! pub struct Migrator;
//!
//! #[async_trait::async_trait]
//! impl MigratorTrait for Migrator {
//!     fn migrations() -> Vec<Box<dyn MigrationTrait>> {
//!         vec![
//!             Box::new(seaorm_auto_audit::migration::Migration),
//!             // ... your application's migrations ...
//!         ]
//!     }
//! }
//! ```
//!
//! The migration creates the same table and indexes as the shipped scripts
//! (`sql/setup.sqlite.sql`, `sql/setup.postgres.sql`,
//! `sql/setup.mysql.sql`), selecting the backend-specific shape at runtime.
//! Rolling it back drops the `audits` table.

use sea_orm::{ConnectionTrait, DbBackend, DbErr};
use sea_orm_migration::{MigrationName, MigrationTrait, SchemaManager};

/// The DDL for SQLite, identical to `sql/setup.sqlite.sql`.
const SQLITE_UP: &str = include_str!("../sql/setup.sqlite.sql");
/// The DDL for Postgres, identical to `sql/setup.postgres.sql`.
const POSTGRES_UP: &str = include_str!("../sql/setup.postgres.sql");
/// The DDL for MySQL, identical to `sql/setup.mysql.sql`.
const MYSQL_UP: &str = include_str!("../sql/setup.mysql.sql");

/// Creates the `audits` table.
///
/// Add this to your migrator's migration list to manage the audit table
/// alongside your other SeaORM migrations. See the [module documentation](self)
/// for an example.
#[derive(Debug, Clone, Copy)]
pub struct Migration;

impl MigrationName for Migration {
    fn name(&self) -> &str {
        "m20261028_000001_create_audits_table"
    }
}

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let backend = manager.get_database_backend();
        let script = match backend {
            DbBackend::Sqlite => SQLITE_UP,
            DbBackend::Postgres => POSTGRES_UP,
            DbBackend::MySql => MYSQL_UP,
            _ => {
                return Err(DbErr::Custom(format!(
                    "seaorm-auto-audit migration: unsupported database backend {backend:?}"
                )));
            }
        };
        apply_script(manager.get_connection(), backend, script).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .get_connection()
            .execute_unprepared("DROP TABLE IF EXISTS audits")
            .await?;
        Ok(())
    }
}

/// Execute a semicolon-separated SQL script, skipping blank statements and
/// comment-only lines.
async fn apply_script<C>(conn: &C, _backend: DbBackend, script: &str) -> Result<(), DbErr>
where
    C: ConnectionTrait,
{
    let stripped = script
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");

    for statement in stripped.split(';') {
        let statement = statement.trim();
        if statement.is_empty() {
            continue;
        }
        conn.execute_unprepared(statement).await?;
    }
    Ok(())
}

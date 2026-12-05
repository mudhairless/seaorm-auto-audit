//! Automatic audit trails for [SeaORM](https://www.sea-ql.org/SeaORM/) entities.
//!
//! Mark a model auditable and every create, update and delete lands in an `audits`
//! table with the before and after state and the user who did it — without each
//! route remembering to write a row.
//!
//! # How it works
//!
//! Three pieces, and only three:
//!
//! 1. **Hooks.** [`ActiveModelBehavior`](sea_orm::ActiveModelBehavior) lifecycle
//!    hooks on the auditable entity, delegating to one shared helper. The helper
//!    receives the same connection handle as the write, so the audit row joins the
//!    write's transaction.
//! 2. **The actor.** A task-local holding *who* is making the change. The actor
//!    is optional: a request with a session carries `Some(user_id)`, a webhook or
//!    a background job carries `None`, and the audit row is written unattributed
//!    rather than skipped. An HTTP request also carries [`RequestMetadata`] —
//!    the client address, URL and user agent — which the middleware captures and
//!    the audit row records.
//! 3. **The stash.** `before_save` cannot see the old row and `after_save` cannot
//!    see it either, so the "before" snapshot is parked on the task-local between
//!    the two hooks.
//!
//! # Quick start
//!
//! ```ignore
//! use sea_orm::entity::prelude::*;
//!
//! // 1. the entity opts in
//! impl seaorm_auto_audit::Auditable for users::Entity {
//!     fn redacted_columns() -> &'static [&'static str] {
//!         &["password_hash"]
//!     }
//! }
//!
//! // 2. the hooks are wired (put this in the entity module)
//! seaorm_auto_audit::impl_audit_hooks!(users::Entity, users::ActiveModel);
//!
//! // 3. the request carries the actor
//! async fn handler(req: Request, next: Next) -> Response {
//!     seaorm_auto_audit::middleware::scope_request(req, next, |req| actor_of(req)).await
//! }
//! ```
//!
//! The middleware in step 3 is the `middleware` module, which exists
//! only with the crate's `axum` feature enabled.
//!
//! # Rules
//!
//! * Audited tables are written with ActiveModel methods (`insert`, `update`,
//!   `save`, `delete`) **inside a transaction**. Repository-style writes
//!   (`Entity::insert(am)`, `Entity::update(am)`) skip SeaORM's hooks
//!   entirely, and `update_without_returning` runs `before_save` but not
//!   `after_save`, which leaves it just as unaudited. For the bulk
//!   methods, use the audited wrappers [`insert_many`], [`update_many`],
//!   [`delete_many`] and [`delete_by_id`] instead of the raw calls. The
//!   `seaorm-auto-audit-check` binary enforces all of this; see [`scan`].
//! * Every audited write runs inside an audit scope ([`scope`]). The scope
//!   carries the actor and the before-state stash; without it the hooks and
//!   wrappers fail loudly rather than writing a half-empty audit row.
//! * `tokio::spawn` does not inherit task-locals. Code spawned mid-request must
//!   re-scope with [`scope`] or [`scope_with_request`].
//!
//! # The rest of the surface
//!
//! * [`Auditable::excluded_columns`] keeps noisy columns out of records
//!   entirely; a redacted column's changes are recorded as a marker, an
//!   excluded column's are not recorded at all.
//! * [`scope_suspended`] runs writes unaudited, for seeders, imports and
//!   backfills, as a named scope at the call site.
//! * [`record_read`] and [`record_reads`] log reads the application marks
//!   itself; SeaORM has no read hooks, so unmarked reads leave no row.
//! * [`prune()`] removes audits by policy (keep the latest N per row, drop
//!   older than an age) as an explicit operation with a dry-run mode.
//! * A stored record diffs itself: [`modified`](crate::audits::Model::modified)
//!   returns the per-column changes a record describes.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

/// How many rows one INSERT statement carries. A statement binds one
/// variable per column per row, and SQLite allows at most 32,766 variables
/// in one statement (Postgres and MySQL allow 65,535), so an unbounded
/// batch of wide rows fails with "too many SQL variables". 256 rows of a
/// 128-column entity still fit the smallest limit.
pub(crate) const STATEMENT_CHUNK: usize = 256;

pub mod auditable;
pub mod audits;
pub mod bulk;
pub mod context;
pub mod hooks;
pub mod id;
#[cfg(feature = "migration")]
pub mod migration;
pub mod prune;
pub mod record;
pub mod redact;
pub mod scan;
mod stash;

#[cfg(feature = "axum")]
pub mod middleware;

#[doc(hidden)]
pub use async_trait;

pub use auditable::Auditable;
pub use audits::Entity as Audits;
pub use bulk::{
    audited_save_many, audited_upsert, delete_by_id, delete_many, insert_many, update_many,
};
pub use context::{
    NO_SCOPE, RequestMetadata, current_request_metadata, current_user_id, scope, scope_comment,
    scope_suspended, scope_with_request,
};
pub use hooks::{
    after_delete, after_save, before_delete, before_save, record_read, record_reads, record_select,
    record_write, write_record, write_records,
};
pub use id::AuditId;
pub use prune::{PruneCounts, PruneMode, PrunePolicy, PrunePolicyBuilder, prune, prune_count};
pub use record::{AuditAction, AuditRecord, ColumnChange, UnknownAction};
pub use redact::{REDACTED, ValueTreatment};

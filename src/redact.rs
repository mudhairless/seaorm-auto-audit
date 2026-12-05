//! Keeping credential material out of the audit trail, and transforming other
//! values before they are stored.
//!
//! Two rules, and the second one is the interesting one:
//!
//! 1. On create and delete, redacted columns are dropped from the snapshot
//!    outright. The action already says the account was created or removed.
//! 2. On update, the raw values are compared *first*, while both are still in
//!    memory. A redacted column that did not change is dropped from both
//!    snapshots; a redacted column that did change is written as
//!    [`REDACTED`] on both sides.
//!
//! Naive redaction breaks the "it changed" requirement: both snapshots are full
//! rows, so replacing a password hash with a constant on both sides makes a
//! password-only update produce two identical snapshots. The audit row exists
//! but looks like a no-op, and nothing says the password was the thing that
//! moved. With the rules above, a redacted column present in an audit row
//! means it changed, and no audit row ever holds a hash.
//!
//! The same principle applies to every column of an update, redacted or not:
//! a value that did not change carries no information about the update, so an
//! update's snapshots hold only the columns that changed. Creates and deletes
//! keep the full row, because there the whole row is the change. An update
//! that changed nothing reconciles to two empty snapshots, and the caller
//! writes no audit row for it.
//!
//! [`ValueTreatment`] extends this to per-column transformations declared with
//! [`Auditable::modified_columns`](crate::Auditable::modified_columns). A
//! treated column is transformed before storage; on updates the raw values are
//! compared first, so a change hidden by the treatment produces no audit row.

use base64::Engine as _;
use serde_json::Value as Json;

/// The marker written in place of a redacted value that changed.
///
/// The marker string is reserved. A real stored value equal to
/// `"[redacted]"` is indistinguishable from a redaction, and
/// [`crate::audits::Model::modified()`] reports such a value as a change on an
/// update.
pub const REDACTED: &str = "[redacted]";

/// How a snapshot column's value is transformed before it is stored.
///
/// `Redact` is the only treatment that guarantees nothing of the original
/// value survives. `Mask` leaves the kept edges in the clear. `Base64` is an
/// encoding, not a protection; anyone can decode it. A `Custom` function is
/// the caller's responsibility. A model that must not leak a value uses
/// `Redact` (or the existing
/// [`redacted_columns()`](crate::Auditable::redacted_columns)).
#[derive(Clone, Copy)]
pub enum ValueTreatment {
    /// Drop the value on create and delete, or write the
    /// [`REDACTED`] marker on both sides of an update. This is the
    /// same behavior as
    /// [`redacted_columns()`](crate::Auditable::redacted_columns).
    Redact,
    /// Keep the first `keep_start` and last `keep_end` characters of the
    /// value's string form, with `"***"` between them. If the string is no
    /// longer than `keep_start + keep_end`, the stored value is the fixed
    /// string `"********"`.
    ///
    /// The string form is the string itself for a JSON string, or the JSON
    /// text for any other JSON value.
    Mask {
        /// Characters kept at the start.
        keep_start: usize,
        /// Characters kept at the end.
        keep_end: usize,
    },
    /// Store the standard base64 encoding of the value's JSON text bytes as a
    /// JSON string.
    Base64,
    /// Store the value returned by the function.
    Custom(fn(&Json) -> Json),
}

impl std::fmt::Debug for ValueTreatment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Redact => f.write_str("Redact"),
            Self::Mask {
                keep_start,
                keep_end,
            } => f
                .debug_struct("Mask")
                .field("keep_start", keep_start)
                .field("keep_end", keep_end)
                .finish(),
            Self::Base64 => f.write_str("Base64"),
            Self::Custom(_) => f.write_str("Custom(..)"),
        }
    }
}

/// Drop the redacted columns from a snapshot.
///
/// Used for creates and deletes, where there is no "before" to compare with.
pub fn drop_columns(snapshot: &mut Json, columns: &[&str]) {
    let Some(object) = snapshot.as_object_mut() else {
        return;
    };
    for column in columns {
        object.remove(*column);
    }
}

/// Apply per-column treatments to a snapshot.
///
/// Used for create and delete snapshots. [`ValueTreatment::Redact`] removes the
/// column (the same as [`drop_columns`]). Other treatments replace the stored
/// value with the transformed value. Columns not present in the snapshot are
/// ignored.
pub fn apply_treatments(snapshot: &mut Json, treatments: &[(&str, ValueTreatment)]) {
    let Some(object) = snapshot.as_object_mut() else {
        return;
    };
    for (column, treatment) in treatments {
        if matches!(treatment, ValueTreatment::Redact) {
            object.remove(*column);
        } else if let Some(value) = object.get(*column).cloned() {
            object.insert((*column).to_owned(), transform_value(&value, treatment));
        }
    }
}

fn transform_value(value: &Json, treatment: &ValueTreatment) -> Json {
    match treatment {
        ValueTreatment::Redact => Json::String(REDACTED.to_owned()),
        ValueTreatment::Mask {
            keep_start,
            keep_end,
        } => mask_value(value, *keep_start, *keep_end),
        ValueTreatment::Base64 => base64_value(value),
        ValueTreatment::Custom(f) => f(value),
    }
}

fn mask_value(value: &Json, keep_start: usize, keep_end: usize) -> Json {
    let text = match value {
        Json::String(s) => s.clone(),
        other => other.to_string(),
    };
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= keep_start + keep_end {
        return Json::String("********".to_owned());
    }
    let start: String = chars[..keep_start].iter().collect();
    let end: String = chars[chars.len() - keep_end..].iter().collect();
    Json::String(format!("{start}***{end}"))
}

fn base64_value(value: &Json) -> Json {
    let text = value.to_string();
    Json::String(base64::engine::general_purpose::STANDARD.encode(text.as_bytes()))
}

/// Reconcile a before/after pair for storage as an update.
///
/// The redacted columns are handled first, while both raw values are still
/// present: a redacted column whose raw values are equal is dropped from both
/// snapshots, and one whose raw values differ is written as [`REDACTED`] on
/// both sides, so the audit row shows that the column moved without showing
/// what it moved to.
///
/// Every other column is then held to the same standard: a column whose
/// values are equal on both sides did not change, so it is dropped from both.
/// A column present on only one side is a change and stays. What remains in
/// the pair is exactly the change the update made.
pub fn reconcile(before: &mut Json, after: &mut Json, columns: &[&str]) {
    reconcile_with_treatments(before, after, columns, &[]);
}

/// Reconcile a before/after pair for storage as an update, applying per-column
/// treatments.
///
/// Treated columns are handled first: a treated column whose raw values are
/// equal is dropped from both snapshots, and a treated column that changed has
/// the treatment applied to both sides. A column listed in both `redacted` and
/// `treatments` is treated, not merely redacted.
///
/// Redacted columns not covered by a treatment are then handled as
/// [`reconcile`] describes: equal values are dropped, changed values become
/// the [`REDACTED`] marker on both sides.
///
/// Every remaining unchanged column is then dropped from both snapshots.
pub fn reconcile_with_treatments(
    before: &mut Json,
    after: &mut Json,
    redacted: &[&str],
    treatments: &[(&str, ValueTreatment)],
) {
    for (column, treatment) in treatments {
        let before_value = before.get(*column).cloned();
        let after_value = after.get(*column).cloned();
        match (before_value, after_value) {
            (None, None) => {}
            (Some(bv), Some(av)) if bv == av => {
                remove(before, column);
                remove(after, column);
            }
            (Some(bv), Some(av)) => {
                let bt = transform_value(&bv, treatment);
                let at = transform_value(&av, treatment);
                if !matches!(treatment, ValueTreatment::Redact) && bt == at {
                    // The raw values differ but the treatment hides the
                    // difference (for example a masked middle changed).
                    remove(before, column);
                    remove(after, column);
                } else {
                    set_value(before, column, bt);
                    set_value(after, column, at);
                }
            }
            (Some(bv), None) => {
                set_treated(before, column, &bv, treatment);
                if matches!(treatment, ValueTreatment::Redact) {
                    set_marker(after, column);
                } else {
                    remove(after, column);
                }
            }
            (None, Some(av)) => {
                if matches!(treatment, ValueTreatment::Redact) {
                    set_marker(before, column);
                } else {
                    remove(before, column);
                }
                set_treated(after, column, &av, treatment);
            }
        }
    }

    for column in redacted {
        if treatments.iter().any(|(name, _)| name == column) {
            continue;
        }
        let before_value = before.get(*column).cloned();
        let after_value = after.get(*column).cloned();
        match (before_value, after_value) {
            (None, None) => {}
            (Some(before_value), Some(after_value)) if before_value == after_value => {
                remove(before, column);
                remove(after, column);
            }
            _ => {
                set_marker(before, column);
                set_marker(after, column);
            }
        }
    }

    let (Some(before_object), Some(after_object)) = (before.as_object(), after.as_object()) else {
        return;
    };
    let unchanged: Vec<String> = before_object
        .iter()
        .filter(|(column, value)| {
            !redacted.contains(&column.as_str())
                && !treatments.iter().any(|(name, _)| *name == column.as_str())
                && after_object.get(*column) == Some(*value)
        })
        .map(|(column, _)| column.clone())
        .collect();
    for column in &unchanged {
        remove(before, column);
        remove(after, column);
    }
}

fn set_value(snapshot: &mut Json, column: &str, value: Json) {
    if let Some(object) = snapshot.as_object_mut() {
        object.insert(column.to_owned(), value);
    }
}

fn set_treated(snapshot: &mut Json, column: &str, value: &Json, treatment: &ValueTreatment) {
    set_value(snapshot, column, transform_value(value, treatment));
}

/// Prepare a create or delete snapshot for storage.
///
/// Excluded columns are dropped first. Redacted columns that have no treatment
/// are dropped. Remaining treated columns are transformed in place. Precedence:
/// excluded wins over treated, treated wins over redacted.
pub fn prepare_snapshot(
    snapshot: &mut Json,
    redacted: &[&str],
    excluded: &[&str],
    treatments: &[(&str, ValueTreatment)],
) {
    drop_columns(snapshot, excluded);
    for column in redacted {
        if !treatments.iter().any(|(name, _)| name == column) {
            remove(snapshot, column);
        }
    }
    apply_treatments(snapshot, treatments);
}

/// Prepare a before/after pair for storage as an update.
///
/// Excluded columns are dropped from both sides first, then
/// [`reconcile_with_treatments`] applies treatments, redaction, and
/// unchanged-column dropping.
pub fn prepare_update(
    before: &mut Json,
    after: &mut Json,
    redacted: &[&str],
    excluded: &[&str],
    treatments: &[(&str, ValueTreatment)],
) {
    drop_columns(before, excluded);
    drop_columns(after, excluded);
    reconcile_with_treatments(before, after, redacted, treatments);
}

/// Whether a reconciled pair holds no change at all: both snapshots are
/// empty objects. An update that reconciles to this is not written as an
/// audit row.
pub fn holds_no_change(before: &Json, after: &Json) -> bool {
    fn is_empty(snapshot: &Json) -> bool {
        snapshot.as_object().is_some_and(|object| object.is_empty())
    }
    is_empty(before) && is_empty(after)
}

/// Remove one column from a snapshot, if the snapshot is an object.
fn remove(snapshot: &mut Json, column: &str) {
    if let Some(object) = snapshot.as_object_mut() {
        object.remove(column);
    }
}

/// Write the redaction marker into a snapshot, if the snapshot is an object.
fn set_marker(snapshot: &mut Json, column: &str) {
    if let Some(object) = snapshot.as_object_mut() {
        object.insert(column.to_owned(), Json::String(REDACTED.to_owned()));
    }
}

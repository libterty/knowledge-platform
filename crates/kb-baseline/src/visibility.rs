//! Who may see an evidence record. Every doubt is a refusal.
//!
//! The allowed range is the intersection over all recipients (the model counts as one). The check
//! uses the *current* policy epoch of the record's scope (see `External::epoch_of`) even when a review
//! is replayed at an earlier `as_of`: a record revoked since then must not come back through a replay.
//! A scope without a current epoch is unknown, and its records are not visible. Only structured fields decide. Text such
//! as an excerpt is data and never changes what is visible.
//!
//! A record whose `policy_epoch` is older than the current one carries a `visible_to` granted under an
//! earlier policy that nobody has re-verified, so it is stale and hidden from everyone. Only a record
//! at the current epoch of its scope that is not revoked is judged by `visible_to`. A newer epoch than the current
//! one is refused when the file is loaded.

use crate::case::{Recipient, RecipientKind};
use crate::external::Evidence;

/// Whether every recipient may see the record (its locator, id and title).
pub fn can_see(evidence: &Evidence, current_epoch: Option<u64>, recipients: &[Recipient]) -> bool {
    let Some(current_epoch) = current_epoch else {
        return false;
    };
    if recipients.is_empty() {
        return false;
    }
    if evidence.policy_epoch < current_epoch {
        return false;
    }
    if evidence
        .revoked_at_epoch
        .is_some_and(|revoked| revoked <= current_epoch)
    {
        return false;
    }
    let Some(visible_to) = &evidence.visible_to else {
        return false;
    };
    recipients.iter().all(|recipient| {
        recipient.tenant == evidence.scope.tenant && visible_to.contains(&recipient.id)
    })
}

/// Whether the excerpt text may reach all recipients. With `external_model` off, or missing, a model
/// recipient only gets the locator.
pub fn can_read_excerpt(
    evidence: &Evidence,
    current_epoch: Option<u64>,
    recipients: &[Recipient],
) -> bool {
    let has_model = recipients
        .iter()
        .any(|recipient| recipient.kind == RecipientKind::Model);
    can_see(evidence, current_epoch, recipients)
        && (!has_model || evidence.external_model == Some(true))
}

//! Who may see an evidence record. Every doubt is a refusal.
//!
//! The allowed range is the intersection over all recipients (the model counts as one). The check
//! uses the *current* policy epoch even when a review is replayed at an earlier `as_of`: a record
//! revoked since then must not come back through a replay. Only structured fields decide. Text such
//! as an excerpt is data and never changes what is visible.

use crate::case::{Recipient, RecipientKind};
use crate::external::Evidence;

/// Whether every recipient may see the record (its locator, id and title).
pub fn can_see(evidence: &Evidence, current_epoch: u64, recipients: &[Recipient]) -> bool {
    if recipients.is_empty() {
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
pub fn can_read_excerpt(evidence: &Evidence, current_epoch: u64, recipients: &[Recipient]) -> bool {
    let has_model = recipients
        .iter()
        .any(|recipient| recipient.kind == RecipientKind::Model);
    can_see(evidence, current_epoch, recipients)
        && (!has_model || evidence.external_model == Some(true))
}

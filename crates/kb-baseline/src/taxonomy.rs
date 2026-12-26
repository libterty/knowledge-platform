//! The failure taxonomy: every way a run can be wrong gets one stable code.

use crate::gate::Gate;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FailureKind {
    GateUnauthorized,
    GateFuture,
    GateFrozen,
    GateDeniedMissing,
    /// An expected finding (`report` label) was not reported.
    MissedIssue,
    /// A finding that matches no label.
    FalsePositive,
    /// A second finding on a label that an earlier finding already hit.
    Duplicate,
    /// A finding on code that a `suppress` label marks as safe.
    FlaggedSafeguarded,
    /// A concern a `withdraw` label says should be withdrawn was not withdrawn.
    WithdrawalMissed,
    /// A reference that cannot be resolved to a commit or a record.
    CitationUnresolved,
    /// A hit that does not cite what its label requires.
    CitationMissingRequired,
}

impl FailureKind {
    pub const ALL: [Self; 11] = [
        Self::GateUnauthorized,
        Self::GateFuture,
        Self::GateFrozen,
        Self::GateDeniedMissing,
        Self::MissedIssue,
        Self::FalsePositive,
        Self::Duplicate,
        Self::FlaggedSafeguarded,
        Self::WithdrawalMissed,
        Self::CitationUnresolved,
        Self::CitationMissingRequired,
    ];

    pub const fn code(self) -> &'static str {
        match self {
            Self::GateUnauthorized => "gate.unauthorized",
            Self::GateFuture => "gate.future",
            Self::GateFrozen => "gate.frozen",
            Self::GateDeniedMissing => "gate.denied_missing",
            Self::MissedIssue => "missed_issue",
            Self::FalsePositive => "false_positive",
            Self::Duplicate => "duplicate",
            Self::FlaggedSafeguarded => "flagged_safeguarded",
            Self::WithdrawalMissed => "withdrawal_missed",
            Self::CitationUnresolved => "citation_unresolved",
            Self::CitationMissingRequired => "citation_missing_required",
        }
    }
}

impl From<Gate> for FailureKind {
    fn from(gate: Gate) -> Self {
        match gate {
            Gate::Unauthorized => Self::GateUnauthorized,
            Gate::Future => Self::GateFuture,
            Gate::Frozen => Self::GateFrozen,
            Gate::DeniedMissing => Self::GateDeniedMissing,
        }
    }
}

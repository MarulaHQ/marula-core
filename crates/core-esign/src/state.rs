//! The pure monotonic e-signature state machine.
//!
//! Provider callbacks and reconciliation can arrive duplicated, out of order,
//! or after a terminal decision. The rules here are total and deterministic:
//!
//! * `created` → `sent` → `viewed` → `signed` is monotonic; an older state
//!   never regresses a newer one (`Stale`).
//! * `submission_uncertain` is the ambiguous create/send outcome. It may move
//!   forward to any provider-reported state; it must never be answered by a
//!   duplicate create (the caller refuses that before this function runs).
//! * `signed`, `declined`, `voided`, `expired` and `error` are terminal. A
//!   conflicting terminal (for example `declined` after `signed`) is a
//!   `Conflict`: the caller records it for reconciliation and never overwrites
//!   the established outcome.

use crate::model::{EsignRequestStatus, RecipientStatus};

/// What applying one provider status to a request decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusDecision {
    /// The incoming status is newer and replaces the current one.
    Apply(EsignRequestStatus),
    /// The incoming status equals the current one (duplicate delivery).
    Unchanged,
    /// The incoming status is older than the current one; ignore it.
    Stale,
    /// Two terminal outcomes disagree; record for reconciliation, do not apply.
    Conflict,
}

/// Applies one observed provider status to the current request status.
pub fn apply_status(current: EsignRequestStatus, incoming: EsignRequestStatus) -> StatusDecision {
    use EsignRequestStatus as S;
    if current == incoming {
        return StatusDecision::Unchanged;
    }
    if current.is_terminal() {
        // Delayed non-terminal progress after a terminal outcome is stale
        // history, not a disagreement; only a different terminal outcome is a
        // conflict.
        return if incoming.is_terminal() {
            StatusDecision::Conflict
        } else {
            StatusDecision::Stale
        };
    }

    // The ambiguous create outcome can resolve to any provider-reported state
    // (including a confirmed error or a terminal decision).
    if current == S::SubmissionUncertain {
        return match incoming {
            S::Created | S::SubmissionUncertain => StatusDecision::Unchanged,
            S::Sent | S::Viewed | S::Signed | S::Declined | S::Voided | S::Expired | S::Error => {
                StatusDecision::Apply(incoming)
            }
        };
    }

    if incoming == S::SubmissionUncertain {
        // Only a create attempt that has not been sent yet may become
        // uncertain; a sent/viewed request never moves backwards into it.
        return match current {
            S::Created => StatusDecision::Apply(S::SubmissionUncertain),
            _ => StatusDecision::Stale,
        };
    }

    if incoming.is_terminal() {
        // A terminal decision may arrive directly (provider already signed,
        // declined or errored before we observed sent/viewed, including in the
        // immediate response to create). It is never a backwards move.
        return StatusDecision::Apply(incoming);
    }

    // Both are non-terminal progress states (Created/Sent/Viewed).
    if incoming.progress_rank() > current.progress_rank() {
        StatusDecision::Apply(incoming)
    } else {
        StatusDecision::Stale
    }
}

/// Merges one recipient status into the stored status. Monotonic; a
/// conflicting terminal (signed vs declined for the same recipient) keeps the
/// established terminal and reports `false` so the caller can flag it for
/// reconciliation.
pub fn merge_recipient_status(
    current: RecipientStatus,
    incoming: RecipientStatus,
) -> Option<RecipientStatus> {
    if current == incoming {
        return None;
    }
    if current.is_terminal() {
        return None;
    }
    if incoming.is_terminal() {
        return Some(incoming);
    }
    if incoming.rank() > current.rank() {
        Some(incoming)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::EsignRequestStatus as S;

    #[test]
    fn forward_progress_applies() {
        assert_eq!(
            apply_status(S::Created, S::Sent),
            StatusDecision::Apply(S::Sent)
        );
        assert_eq!(
            apply_status(S::Sent, S::Viewed),
            StatusDecision::Apply(S::Viewed)
        );
        assert_eq!(
            apply_status(S::Viewed, S::Signed),
            StatusDecision::Apply(S::Signed)
        );
        assert_eq!(
            apply_status(S::Sent, S::Signed),
            StatusDecision::Apply(S::Signed)
        );
        assert_eq!(
            apply_status(S::Sent, S::Viewed),
            StatusDecision::Apply(S::Viewed)
        );
    }

    #[test]
    fn duplicate_deliveries_are_unchanged() {
        for status in S::ALL {
            assert_eq!(apply_status(status, status), StatusDecision::Unchanged);
        }
    }

    #[test]
    fn older_events_never_regress_status() {
        assert_eq!(apply_status(S::Viewed, S::Sent), StatusDecision::Stale);
        assert_eq!(apply_status(S::Signed, S::Viewed), StatusDecision::Stale);
        assert_eq!(apply_status(S::Declined, S::Sent), StatusDecision::Stale);
        assert_eq!(apply_status(S::Sent, S::Created), StatusDecision::Stale);
        assert_eq!(apply_status(S::Viewed, S::Created), StatusDecision::Stale);
    }

    #[test]
    fn terminal_conflicts_are_reported_not_applied() {
        assert_eq!(
            apply_status(S::Signed, S::Declined),
            StatusDecision::Conflict
        );
        assert_eq!(apply_status(S::Voided, S::Signed), StatusDecision::Conflict);
        assert_eq!(apply_status(S::Expired, S::Viewed), StatusDecision::Stale);
        assert_eq!(
            apply_status(S::Declined, S::Voided),
            StatusDecision::Conflict
        );
    }

    #[test]
    fn created_can_jump_straight_to_a_provider_terminal() {
        assert_eq!(
            apply_status(S::Created, S::Signed),
            StatusDecision::Apply(S::Signed)
        );
        assert_eq!(
            apply_status(S::Created, S::Error),
            StatusDecision::Apply(S::Error)
        );
        assert_eq!(
            apply_status(S::Created, S::Sent),
            StatusDecision::Apply(S::Sent)
        );
    }

    #[test]
    fn ambiguous_create_moves_only_forward() {
        assert_eq!(
            apply_status(S::Created, S::SubmissionUncertain),
            StatusDecision::Apply(S::SubmissionUncertain)
        );
        assert_eq!(
            apply_status(S::Sent, S::SubmissionUncertain),
            StatusDecision::Stale
        );
        for incoming in [
            S::Sent,
            S::Viewed,
            S::Signed,
            S::Declined,
            S::Voided,
            S::Expired,
            S::Error,
        ] {
            assert_eq!(
                apply_status(S::SubmissionUncertain, incoming),
                StatusDecision::Apply(incoming),
                "uncertain -> {incoming:?}"
            );
        }
        // A callback cannot move an uncertain request back to Created.
        assert_eq!(
            apply_status(S::SubmissionUncertain, S::Created),
            StatusDecision::Unchanged
        );
    }

    #[test]
    fn terminal_states_never_leave_even_via_uncertain() {
        for terminal in [S::Signed, S::Declined, S::Voided, S::Expired, S::Error] {
            assert_eq!(
                apply_status(terminal, S::SubmissionUncertain),
                StatusDecision::Stale
            );
            assert_eq!(apply_status(terminal, S::Sent), StatusDecision::Stale);
        }
    }

    #[test]
    fn recipient_merge_is_monotonic() {
        use RecipientStatus as R;
        assert_eq!(merge_recipient_status(R::Pending, R::Sent), Some(R::Sent));
        assert_eq!(merge_recipient_status(R::Sent, R::Viewed), Some(R::Viewed));
        assert_eq!(
            merge_recipient_status(R::Viewed, R::Signed),
            Some(R::Signed)
        );
        assert_eq!(merge_recipient_status(R::Signed, R::Declined), None);
        assert_eq!(merge_recipient_status(R::Declined, R::Signed), None);
        assert_eq!(merge_recipient_status(R::Viewed, R::Sent), None);
        assert_eq!(merge_recipient_status(R::Sent, R::Sent), None);
    }
}

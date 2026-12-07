use super::{Error, text_enum};

text_enum!(State {
    NotStarted => "not_started",
    AwaitingDocument => "awaiting_document",
    DocumentReceived => "document_received",
    Processing => "processing",
    ManualReview => "manual_review",
    Verified => "verified",
    Rejected => "rejected",
    Expired => "expired",
    Cancelled => "cancelled",
    Revoked => "revoked",
});

text_enum!(Action {
    Start => "start",
    Upload => "upload",
    Submit => "submit",
    Processed => "processed",
    ProcessFail => "process_fail",
    Approve => "approve",
    Reject => "reject",
    Revoke => "revoke",
    AutoApprove => "auto_approve",
    Retry => "retry",
    Cancel => "cancel",
    Expire => "expire",
    ProcessError => "process_error",
});

pub fn transition(from: State, action: Action) -> Result<State, Error> {
    use Action as A;
    use State as S;
    let next = match (from, action) {
        (S::NotStarted, A::Start) => S::AwaitingDocument,
        (S::AwaitingDocument | S::DocumentReceived, A::Upload) => S::DocumentReceived,
        (S::AwaitingDocument | S::DocumentReceived, A::Cancel) => S::Cancelled,
        (S::AwaitingDocument | S::DocumentReceived, A::Expire) => S::Expired,
        (S::DocumentReceived, A::Submit) => S::Processing,
        (S::Processing, A::Processed | A::ProcessError) => S::ManualReview,
        (S::Processing, A::ProcessFail) => S::Rejected,
        (S::ManualReview, A::Approve | A::AutoApprove) => S::Verified,
        (S::ManualReview, A::Reject) => S::Rejected,
        (S::ManualReview, A::Cancel) => S::Cancelled,
        (S::Verified, A::Revoke) => S::Revoked,
        (S::Rejected, A::Retry) => S::AwaitingDocument,
        _ => return Err(Error::InvalidTransition(format!("{action} from {from}"))),
    };
    Ok(next)
}

impl State {
    pub fn terminal(self) -> bool {
        matches!(
            self,
            State::Verified | State::Rejected | State::Expired | State::Cancelled | State::Revoked
        )
    }
}

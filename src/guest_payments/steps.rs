use chrono::{DateTime, Utc};

use super::PaymentStatus;
use crate::bookings::Status;

const NEVER_CHARGED: &str = "a finished stay was never charged";
const CHARGED_EARLY: &str = "Stripe shows a charge before the host answered";
const CHARGE_MISSING: &str = "Stripe no longer shows the charge for a paid stay";
const UNEXPECTED: &str = "Stripe shows a payment state we do not handle";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    NoCheckout,
    Open {
        url: String,
    },
    Unexpected {
        state: String,
    },
    Held {
        intent_id: String,
        charge_id: String,
    },
    Charged {
        intent_id: String,
        charge_id: String,
        transfer_id: String,
        charged_at: Option<DateTime<Utc>>,
    },
    HoldLost,
    Gone,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Wait,
    WaitAndReport(&'static str),
    EndCheckout,
    RecordHold,
    Capture,
    RecordCharge,
    FailWithHold,
    FailWithoutHold,
    ReleaseHold,
    FinishRelease,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Circumstances {
    pub end_checkout: bool,
    pub out_of_time: bool,
    pub capture_refused: bool,
}

pub fn next_step(payment: PaymentStatus, booking: Status, seen: &Seen, now: Circumstances) -> Step {
    let over = matches!(booking, Status::Cancelled | Status::Declined);
    match payment {
        PaymentStatus::AwaitingCard => awaiting_card(over, seen, now),
        PaymentStatus::Held if over => after_the_end(seen),
        PaymentStatus::Held => held(booking, seen),
        PaymentStatus::Capturing if over => after_the_end(seen),
        PaymentStatus::Capturing => capturing(booking, seen, now),
        PaymentStatus::Releasing => match seen {
            Seen::Charged { .. } => Step::RecordCharge,
            Seen::Gone | Seen::HoldLost => Step::FinishRelease,
            Seen::Held { .. } => Step::ReleaseHold,
            _ => Step::WaitAndReport(UNEXPECTED),
        },
        PaymentStatus::Paid => match seen {
            Seen::Charged { .. } => Step::RecordCharge,
            _ => Step::WaitAndReport(CHARGE_MISSING),
        },
        PaymentStatus::Released | PaymentStatus::Failed => Step::Wait,
    }
}

fn awaiting_card(over: bool, seen: &Seen, now: Circumstances) -> Step {
    let ending = over || now.end_checkout || now.out_of_time;
    match seen {
        Seen::Held { .. } | Seen::Charged { .. } => Step::RecordHold,
        Seen::Gone | Seen::HoldLost => Step::FinishRelease,
        Seen::NoCheckout if ending => Step::FinishRelease,
        Seen::Open { .. } if ending => Step::EndCheckout,
        Seen::Unexpected { .. } => Step::WaitAndReport(UNEXPECTED),
        Seen::NoCheckout | Seen::Open { .. } => Step::Wait,
    }
}

fn after_the_end(seen: &Seen) -> Step {
    match seen {
        Seen::Held { .. } | Seen::Charged { .. } | Seen::Gone | Seen::HoldLost => Step::ReleaseHold,
        Seen::NoCheckout | Seen::Open { .. } | Seen::Unexpected { .. } => {
            Step::WaitAndReport(UNEXPECTED)
        }
    }
}

fn held(booking: Status, seen: &Seen) -> Step {
    match (booking, seen) {
        (Status::Completed, _) => Step::WaitAndReport(NEVER_CHARGED),
        (_, Seen::Gone | Seen::HoldLost) => Step::FailWithHold,
        (Status::Confirmed, Seen::Held { .. } | Seen::Charged { .. }) => Step::Capture,
        (_, Seen::Held { .. }) => Step::Wait,
        (_, Seen::Charged { .. }) => Step::WaitAndReport(CHARGED_EARLY),
        _ => Step::WaitAndReport(UNEXPECTED),
    }
}

fn capturing(booking: Status, seen: &Seen, now: Circumstances) -> Step {
    match seen {
        Seen::Charged { .. } => Step::RecordCharge,
        _ if booking == Status::Completed => Step::WaitAndReport(NEVER_CHARGED),
        Seen::Gone | Seen::HoldLost => Step::FailWithoutHold,
        Seen::Held { .. } if now.capture_refused => Step::FailWithHold,
        Seen::Held { .. } => Step::Capture,
        Seen::NoCheckout | Seen::Open { .. } | Seen::Unexpected { .. } => {
            Step::WaitAndReport(UNEXPECTED)
        }
    }
}

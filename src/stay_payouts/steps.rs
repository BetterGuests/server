use chrono::{DateTime, TimeDelta, Utc};

use super::{HostSees, PayoutStatus, WaitingFor};

const NORMALLY_SENT_WITHIN: TimeDelta = TimeDelta::hours(24);
const ACCOUNT_HOLD: &str = "account";
const MISSING: &str = "Stripe no longer shows a payout it had made";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Seen {
    Nothing,
    Live {
        payout_id: String,
        reached_the_bank: bool,
    },
    Dead {
        payout_id: String,
        bank_id: String,
        code: String,
    },
    Odd {
        problem: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    Wait,
    Report(String),
    RecordSent,
    RecordPaid,
    RecordFailed,
    TryToSend,
    GiveUpSending,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Circumstances {
    pub may_send: bool,
    pub sending_too_long: bool,
}

pub fn next_step(status: PayoutStatus, seen: &Seen, now: Circumstances) -> Step {
    use PayoutStatus::{Failed, Paid, Sending, Sent, Waiting};
    match (status, seen) {
        (_, Seen::Odd { problem }) => Step::Report(problem.clone()),
        (_, Seen::Dead { .. }) => Step::RecordFailed,
        (
            Sent,
            Seen::Live {
                reached_the_bank: true,
                ..
            },
        ) => Step::RecordPaid,
        (Sent | Paid, Seen::Live { .. }) => Step::Wait,
        (Waiting | Sending | Failed, Seen::Live { .. }) => Step::RecordSent,
        (Sent | Paid, Seen::Nothing) => Step::Report(MISSING.to_owned()),
        (Waiting | Sending | Failed, Seen::Nothing) if now.may_send => Step::TryToSend,
        (Sending, Seen::Nothing) if now.sending_too_long => Step::GiveUpSending,
        (Waiting | Sending | Failed, Seen::Nothing) => Step::Wait,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Standing {
    pub status: PayoutStatus,
    pub hold: String,
    pub waiting_for: Option<WaitingFor>,
    pub bank_refused: bool,
    pub due_at: DateTime<Utc>,
    pub payouts_on: bool,
}

pub fn host_sees(standing: &Standing, now: DateTime<Utc>) -> HostSees {
    match standing.status {
        PayoutStatus::Paid => return HostSees::Paid,
        PayoutStatus::Sent => return HostSees::Sent,
        PayoutStatus::Failed if !standing.bank_refused => return HostSees::Checking,
        PayoutStatus::Failed | PayoutStatus::Waiting | PayoutStatus::Sending => {}
    }
    if standing.hold == ACCOUNT_HOLD {
        return HostSees::FixAccount;
    }
    if !standing.hold.is_empty() {
        return HostSees::Paused;
    }
    if standing.status == PayoutStatus::Failed {
        return HostSees::FixBank;
    }
    if now < standing.due_at {
        return HostSees::Scheduled;
    }
    if !standing.payouts_on {
        return HostSees::Checking;
    }
    match standing.waiting_for {
        Some(WaitingFor::Clearing) => HostSees::Clearing,
        Some(WaitingFor::Bank) => HostSees::FixBank,
        Some(WaitingFor::Refund | WaitingFor::Dispute) => HostSees::Paused,
        Some(WaitingFor::Shortfall | WaitingFor::Stripe) => HostSees::Checking,
        None if now > standing.due_at + NORMALLY_SENT_WITHIN => HostSees::Checking,
        None => HostSees::Preparing,
    }
}

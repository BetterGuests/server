use chrono::{TimeDelta, Utc};

use super::super::steps::{Circumstances, Seen, Standing, Step, host_sees, next_step};
use super::super::*;

fn live(reached_the_bank: bool) -> Seen {
    Seen::Live {
        payout_id: "po_1".to_owned(),
        reached_the_bank,
    }
}

fn dead() -> Seen {
    Seen::Dead {
        payout_id: "po_1".to_owned(),
        bank_id: "ba_1".to_owned(),
        code: "no_account".to_owned(),
    }
}

#[test]
fn every_state_and_answer_leads_to_one_allowed_move() {
    use PayoutStatus::{Failed, Paid, Sending, Sent, Waiting};
    let ready = Circumstances {
        may_send: true,
        sending_too_long: false,
    };
    let held = Circumstances::default();
    let held_too_long = Circumstances {
        may_send: false,
        sending_too_long: true,
    };
    let missing = Step::Report("Stripe no longer shows a payout it had made".to_owned());
    for (status, seen, now, wanted) in [
        (Waiting, Seen::Nothing, ready, Step::TryToSend),
        (Waiting, Seen::Nothing, held, Step::Wait),
        (Waiting, live(false), ready, Step::RecordSent),
        (Waiting, dead(), ready, Step::RecordFailed),
        (Sending, Seen::Nothing, ready, Step::TryToSend),
        (Sending, Seen::Nothing, held, Step::Wait),
        (Sending, Seen::Nothing, held_too_long, Step::GiveUpSending),
        (Sending, live(false), held, Step::RecordSent),
        (Sending, live(true), held, Step::RecordSent),
        (Sending, dead(), held, Step::RecordFailed),
        (Sent, live(false), ready, Step::Wait),
        (Sent, live(true), held, Step::RecordPaid),
        (Sent, dead(), held, Step::RecordFailed),
        (Sent, Seen::Nothing, ready, missing.clone()),
        (Paid, live(true), ready, Step::Wait),
        (Paid, dead(), ready, Step::RecordFailed),
        (Paid, Seen::Nothing, ready, missing),
        (Failed, Seen::Nothing, ready, Step::TryToSend),
        (Failed, Seen::Nothing, held, Step::Wait),
        (Failed, live(false), ready, Step::RecordSent),
    ] {
        assert_eq!(next_step(status, &seen, now), wanted, "{status:?} {seen:?}");
    }
    for status in [Waiting, Sending, Sent, Paid, Failed] {
        let odd = Seen::Odd {
            problem: "two payouts".to_owned(),
        };
        assert_eq!(
            next_step(status, &odd, ready),
            Step::Report("two payouts".to_owned())
        );
    }
}

#[test]
fn the_host_is_told_what_is_true_in_every_state() {
    let now = Utc::now();
    let due = Standing {
        status: PayoutStatus::Waiting,
        hold: String::new(),
        waiting_for: None,
        bank_refused: false,
        due_at: now - TimeDelta::hours(1),
        payouts_on: true,
    };
    let early = Standing {
        due_at: now + TimeDelta::hours(1),
        ..due.clone()
    };
    let with_hold = |hold: &str| Standing {
        hold: hold.to_owned(),
        ..early.clone()
    };
    let waits = |reason| Standing {
        waiting_for: Some(reason),
        ..due.clone()
    };
    let refused = Standing {
        status: PayoutStatus::Failed,
        bank_refused: true,
        ..due.clone()
    };
    for (standing, wanted) in [
        (early.clone(), HostSees::Scheduled),
        (due.clone(), HostSees::Preparing),
        (with_hold("account"), HostSees::FixAccount),
        (with_hold("report"), HostSees::Paused),
        (with_hold("ban"), HostSees::Paused),
        (with_hold("refund"), HostSees::Paused),
        (waits(WaitingFor::Clearing), HostSees::Clearing),
        (waits(WaitingFor::Bank), HostSees::FixBank),
        (waits(WaitingFor::Dispute), HostSees::Paused),
        (waits(WaitingFor::Refund), HostSees::Paused),
        (waits(WaitingFor::Shortfall), HostSees::Checking),
        (waits(WaitingFor::Stripe), HostSees::Checking),
        (
            Standing {
                payouts_on: false,
                ..due.clone()
            },
            HostSees::Checking,
        ),
        (
            Standing {
                due_at: now - TimeDelta::hours(25),
                ..due.clone()
            },
            HostSees::Checking,
        ),
        (refused.clone(), HostSees::FixBank),
        (
            Standing {
                bank_refused: false,
                ..refused
            },
            HostSees::Checking,
        ),
        (
            Standing {
                status: PayoutStatus::Sent,
                ..due.clone()
            },
            HostSees::Sent,
        ),
        (
            Standing {
                status: PayoutStatus::Paid,
                hold: "report".to_owned(),
                ..due
            },
            HostSees::Paid,
        ),
    ] {
        assert_eq!(host_sees(&standing, now), wanted, "{standing:?}");
    }
}

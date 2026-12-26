use super::super::fee_on;
use super::super::steps::{Circumstances, Seen, Step, next_step};
use super::super::{Error, PaymentStatus, StripeFailure, stripe::card_refused};
use crate::bookings::Status;
use crate::stripe_api::StripeError;

fn open() -> Seen {
    Seen::Open {
        url: "https://checkout.stripe.com/c/cs_1".to_owned(),
    }
}

fn held() -> Seen {
    Seen::Held {
        intent_id: "pi_1".to_owned(),
        charge_id: "ch_1".to_owned(),
    }
}

fn charged() -> Seen {
    Seen::Charged {
        intent_id: "pi_1".to_owned(),
        charge_id: "ch_1".to_owned(),
        transfer_id: "tr_1".to_owned(),
        charged_at: None,
    }
}

#[test]
fn every_payment_state_has_the_step_the_money_rules_name() {
    use PaymentStatus::{AwaitingCard, Capturing, Held, Paid, Releasing};
    use Status::{AwaitingPayment, Cancelled, Confirmed, Declined, Requested};
    let plain = Circumstances::default();
    let backing_out = Circumstances {
        end_checkout: true,
        ..plain
    };
    let out_of_time = Circumstances {
        out_of_time: true,
        ..plain
    };
    let refused = Circumstances {
        capture_refused: true,
        ..plain
    };
    let cases = [
        (AwaitingCard, AwaitingPayment, open(), plain, Step::Wait),
        (
            AwaitingCard,
            AwaitingPayment,
            open(),
            backing_out,
            Step::EndCheckout,
        ),
        (
            AwaitingCard,
            AwaitingPayment,
            open(),
            out_of_time,
            Step::EndCheckout,
        ),
        (AwaitingCard, Cancelled, open(), plain, Step::EndCheckout),
        (
            AwaitingCard,
            AwaitingPayment,
            held(),
            backing_out,
            Step::RecordHold,
        ),
        (AwaitingCard, Cancelled, held(), plain, Step::RecordHold),
        (
            AwaitingCard,
            AwaitingPayment,
            Seen::Gone,
            plain,
            Step::FinishRelease,
        ),
        (
            AwaitingCard,
            AwaitingPayment,
            Seen::NoCheckout,
            plain,
            Step::Wait,
        ),
        (
            AwaitingCard,
            AwaitingPayment,
            Seen::NoCheckout,
            out_of_time,
            Step::FinishRelease,
        ),
        (Held, Requested, held(), plain, Step::Wait),
        (Held, Requested, Seen::Gone, plain, Step::FailWithHold),
        (Held, Confirmed, held(), plain, Step::Capture),
        (Held, Confirmed, Seen::Gone, plain, Step::FailWithHold),
        (Held, Declined, held(), plain, Step::ReleaseHold),
        (Held, Cancelled, charged(), plain, Step::ReleaseHold),
        (Capturing, Confirmed, held(), plain, Step::Capture),
        (Capturing, Confirmed, held(), refused, Step::FailWithHold),
        (Capturing, Confirmed, charged(), refused, Step::RecordCharge),
        (
            Capturing,
            Confirmed,
            Seen::Gone,
            plain,
            Step::FailWithoutHold,
        ),
        (
            Capturing,
            Confirmed,
            Seen::HoldLost,
            plain,
            Step::FailWithoutHold,
        ),
        (Held, Requested, Seen::HoldLost, plain, Step::FailWithHold),
        (Held, Cancelled, Seen::HoldLost, plain, Step::ReleaseHold),
        (
            Releasing,
            Cancelled,
            Seen::HoldLost,
            plain,
            Step::FinishRelease,
        ),
        (Paid, Confirmed, charged(), plain, Step::RecordCharge),
        (Capturing, Cancelled, held(), plain, Step::ReleaseHold),
        (Capturing, Cancelled, charged(), plain, Step::ReleaseHold),
        (Releasing, Cancelled, held(), plain, Step::ReleaseHold),
        (Releasing, Cancelled, Seen::Gone, plain, Step::FinishRelease),
        (Releasing, Cancelled, charged(), plain, Step::RecordCharge),
    ];
    for (payment, booking, seen, now, wanted) in cases {
        assert_eq!(
            next_step(payment, booking, &seen, now),
            wanted,
            "{payment:?} {booking:?} {seen:?} {now:?}"
        );
    }
}

#[test]
fn a_state_we_do_not_handle_is_reported_and_never_waited_on() {
    use PaymentStatus::{AwaitingCard, Capturing, Held, Paid, Releasing};
    use Status::{AwaitingPayment, Cancelled, Confirmed, Requested};
    let odd = Seen::Unexpected {
        state: "processing".to_owned(),
    };
    for (payment, booking) in [
        (AwaitingCard, AwaitingPayment),
        (Held, Requested),
        (Held, Confirmed),
        (Held, Cancelled),
        (Capturing, Confirmed),
        (Capturing, Cancelled),
        (Releasing, Cancelled),
        (Paid, Confirmed),
    ] {
        let step = next_step(payment, booking, &odd, Circumstances::default());
        assert!(
            matches!(step, Step::WaitAndReport(_)),
            "{payment:?} {booking:?} {step:?}"
        );
    }
}

#[test]
fn only_a_card_error_or_an_expired_hold_counts_as_the_card_failing() {
    let answer = |status, code: &str, kind: &str| Error::Stripe {
        action: "charge the held card",
        failure: StripeFailure::Api(Box::new(StripeError {
            status,
            code: code.to_owned(),
            kind: kind.to_owned(),
            ..StripeError::default()
        })),
    };
    assert!(card_refused(&answer(402, "card_declined", "card_error")));
    assert!(card_refused(&answer(
        400,
        "charge_expired_for_capture",
        "invalid_request_error"
    )));
    assert!(card_refused(&answer(
        400,
        "capture_charge_authorization_expired",
        "invalid_request_error"
    )));
    for unclear in [
        answer(
            400,
            "insufficient_capabilities_for_transfer",
            "invalid_request_error",
        ),
        answer(400, "account_invalid", "invalid_request_error"),
        answer(402, "processing_error", "card_error"),
        Error::Stripe {
            action: "charge the held card",
            failure: StripeFailure::Api(Box::new(StripeError {
                status: 402,
                code: "card_declined".to_owned(),
                decline_code: "processing_error".to_owned(),
                kind: "card_error".to_owned(),
                ..StripeError::default()
            })),
        },
        answer(400, "parameter_invalid", "invalid_request_error"),
        answer(
            400,
            "payment_intent_unexpected_state",
            "invalid_request_error",
        ),
        answer(400, "", "idempotency_error"),
        answer(401, "", "invalid_request_error"),
        answer(404, "resource_missing", "invalid_request_error"),
        answer(409, "idempotency_key_in_use", "invalid_request_error"),
        answer(429, "rate_limit", "invalid_request_error"),
        answer(500, "", "api_error"),
        Error::TimedOut {
            action: "charge the held card",
        },
    ] {
        assert!(!card_refused(&unclear), "{unclear}");
    }
}

#[test]
fn the_fee_never_passes_the_price() {
    for (price, fee) in [(100_000, 10_030), (40_000, 4_030), (30, 30), (0, 0)] {
        assert_eq!(fee_on(price), fee, "{price}");
    }
}

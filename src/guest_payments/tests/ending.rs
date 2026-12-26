use chrono::{TimeDelta, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::PostgresStore;
use super::super::store::{Claimed, Held};
use super::fakes::{STAY_CENTS, Setup};
use crate::bookings::{self, PaymentState};

const LONG_AGO: &str = "UPDATE app.bookings SET created_at = now() - interval '13 hours', requested_at = now() - interval '13 hours' WHERE id = $1";

#[tokio::test]
async fn decline_and_no_answer_release_the_hold() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let declined = setup.request(20).await;
    setup
        .bookings()
        .decline(setup.host_id, declined, "")
        .await
        .unwrap();
    setup.until(declined, ("declined", "released")).await;

    let unanswered = setup.request(30).await;
    setup.run(LONG_AGO, unanswered).await;
    setup.cancellations().expire_requests().await.unwrap();
    setup.until(unanswered, ("cancelled", "released")).await;
    assert_eq!(
        setup.row(unanswered).await["cancelled_by"],
        json!("expired")
    );

    for booking_id in [declined, unanswered] {
        assert_eq!(setup.world().intent_status(booking_id), "canceled");
        let mine = setup
            .bookings()
            .get(setup.guest_id, booking_id)
            .await
            .unwrap();
        assert_eq!(mine.payment, Some(PaymentState::HoldReleased));
    }
    assert_eq!(setup.world().charges, 0);
}

#[tokio::test]
async fn the_answer_clock_starts_when_the_card_is_held() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let due = async |booking_id: Uuid| -> bool {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.expired_booking_requests(500) e WHERE e.booking_id = $1)",
        )
        .bind(booking_id)
        .fetch_one(&setup.pool)
        .await
        .unwrap()
    };
    let booking_id = setup.request(20).await;
    setup
        .run(
            "UPDATE app.bookings SET created_at = now() - interval '13 hours' WHERE id = $1",
            booking_id,
        )
        .await;
    assert!(!due(booking_id).await, "the card was held a moment ago");
    setup
        .run(
            "UPDATE app.bookings SET requested_at = now() - interval '721 minutes' WHERE id = $1",
            booking_id,
        )
        .await;
    assert!(due(booking_id).await);
}

#[tokio::test]
async fn backing_out_withdrawing_and_the_team_release_the_hold() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let backed_out = setup.start_paying(20).await.id;
    setup
        .bookings()
        .cancel(setup.guest_id, backed_out)
        .await
        .unwrap();
    assert_eq!(setup.statuses(backed_out).await, ("cancelled", "released"));
    assert_eq!(setup.world().session_of(backed_out).1.status, "expired");
    assert!(setup.outside.told(setup.host_id).is_empty());

    let just_paid = setup.start_paying(20).await.id;
    setup.world().place_hold(just_paid);
    setup
        .bookings()
        .cancel(setup.guest_id, just_paid)
        .await
        .unwrap();
    setup.until(just_paid, ("cancelled", "released")).await;
    assert_eq!(setup.world().intent_status(just_paid), "canceled");

    let team_member = setup.make_team_member().await;
    let open = setup.start_paying(30).await.id;
    let told_before = setup.outside.told(setup.host_id).len();
    let requested = setup.request(40).await;
    setup.ban(setup.guest_id).await;
    for booking_id in [open, requested] {
        setup
            .cancellations()
            .team_cancel(team_member, booking_id)
            .await
            .unwrap();
        setup.until(booking_id, ("cancelled", "released")).await;
    }
    assert_eq!(
        setup.outside.told(setup.host_id).len() - told_before,
        1,
        "the host hears only about the request they had seen"
    );
    assert_eq!(setup.world().charges, 0);
}

#[tokio::test]
async fn a_ban_or_takedown_ends_a_request_without_waiting_twelve_hours() {
    for by_ban in [true, false] {
        let Some(setup) = Setup::start().await else {
            return;
        };
        let requested = setup.request(20).await;
        let paying = setup.start_paying(30).await.id;
        if by_ban {
            setup.ban(setup.host_id).await;
        } else {
            setup
                .run(
                    "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
                     SELECT id, host_id, 'A test takedown', 'team' FROM app.listings WHERE id = $1",
                    setup.listing_id,
                )
                .await;
        }
        setup.cancellations().expire_requests().await.unwrap();
        setup.until(requested, ("cancelled", "released")).await;

        setup.world().place_hold(paying);
        setup.service().settle(paying, false).await.unwrap();
        assert_eq!(setup.statuses(paying).await, ("cancelled", "released"));
        assert_eq!(setup.row(paying).await["requested_at"], Value::Null);
    }
}

#[tokio::test]
async fn a_hold_landing_after_the_request_ended_is_released() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.start_paying(20).await.id;
    setup
        .run(
            "UPDATE app.bookings SET status = 'cancelled' WHERE id = $1",
            booking_id,
        )
        .await;
    setup.world().place_hold(booking_id);
    let sent = setup
        .deliver(
            &setup.receiver(),
            &format!("evt_{}", Uuid::new_v4().simple()),
            "checkout.session.completed",
            booking_id,
        )
        .await;
    assert!(sent.is_success());
    assert_eq!(setup.statuses(booking_id).await, ("cancelled", "released"));
    assert_eq!(setup.world().intent_status(booking_id), "canceled");
    assert_eq!(setup.world().charges, 0);
    assert!(setup.outside.told(setup.host_id).is_empty());
}

#[tokio::test]
async fn a_checkout_left_open_ends_after_35_minutes() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.start_paying(20).await.id;
    setup
        .run(
            "UPDATE app.guest_payments SET created_at = now() - interval '36 minutes' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    setup
        .service_when(false)
        .check_open_payments()
        .await
        .unwrap();
    setup.until(booking_id, ("cancelled", "released")).await;
    let mine = setup
        .bookings()
        .get(setup.guest_id, booking_id)
        .await
        .unwrap();
    assert_eq!(mine.payment, Some(PaymentState::NotFinished));
}

#[tokio::test]
async fn cancelling_during_a_charge_ends_correctly() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let store = PostgresStore::new(setup.pool.clone());
    for (days, already_charged) in [(20, false), (30, true)] {
        let booking_id = setup.request(days).await;
        setup.world().down = true;
        setup
            .bookings()
            .approve(setup.host_id, booking_id)
            .await
            .unwrap();
        setup.world().down = false;
        let held = Held {
            booking_id,
            lease: Uuid::new_v4(),
        };
        assert!(matches!(store.claim(held).await.unwrap(), Claimed::Yes(_)));
        store.begin_capture(held).await.unwrap();
        assert_eq!(setup.statuses(booking_id).await, ("confirmed", "capturing"));

        setup
            .cancellations()
            .cancel(setup.guest_id, booking_id)
            .await
            .unwrap();
        assert!(
            store.begin_capture(held).await.is_err(),
            "a cancelled booking must never be charged"
        );
        if already_charged {
            setup.world().charge(booking_id);
        }
        store.free(held, "").await.unwrap();
        let _ = setup.service().settle(booking_id, false).await;

        if already_charged {
            setup.until(booking_id, ("cancelled", "paid")).await;
            let row = setup.row(booking_id).await;
            assert!(row["full_refund_due_at"].is_string(), "{row}");
            let mine = setup
                .bookings()
                .get(setup.guest_id, booking_id)
                .await
                .unwrap();
            assert_eq!(mine.payment, Some(PaymentState::RefundDue));
            assert_eq!(mine.total_cents, STAY_CENTS);
        } else {
            setup.until(booking_id, ("cancelled", "released")).await;
            assert_eq!(setup.world().charges, 0);
        }
        assert_eq!(setup.calls("POST", "/capture"), 0);
    }
}

#[tokio::test]
async fn a_request_that_ended_cannot_be_approved_and_charged() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    let bookings = setup.bookings();
    let (approved, withdrawn) = tokio::join!(
        bookings.approve(setup.host_id, booking_id),
        bookings.cancel(setup.guest_id, booking_id),
    );
    if withdrawn.is_ok() {
        assert!(
            matches!(
                approved,
                Err(bookings::Error::NotAwaitingApproval | bookings::Error::BookingNotFound)
            ),
            "{approved:?}"
        );
        setup.until(booking_id, ("cancelled", "released")).await;
        assert_eq!(setup.world().charges, 0);
    } else {
        setup.until(booking_id, ("confirmed", "paid")).await;
        assert_eq!(setup.world().charges, 1);
    }
}

#[tokio::test]
async fn a_full_refund_is_decided_by_the_time_stripe_took_the_charge() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    for (days, minutes_after_cancelling, full_refund) in [(20, -5, false), (30, 5, true)] {
        let booking_id = setup.request(days).await;
        setup.world().down = true;
        setup
            .bookings()
            .approve(setup.host_id, booking_id)
            .await
            .unwrap();
        setup
            .cancellations()
            .cancel(setup.guest_id, booking_id)
            .await
            .unwrap();
        setup.world().charge_at(
            booking_id,
            Utc::now() + TimeDelta::minutes(minutes_after_cancelling),
        );
        setup.world().charge_details_late = true;
        setup.world().down = false;
        let _ = setup.service().settle(booking_id, false).await;
        setup.until(booking_id, ("cancelled", "paid")).await;
        assert_eq!(
            setup.row(booking_id).await["full_refund_due_at"],
            Value::Null,
            "not decided before Stripe gives the time"
        );

        setup.world().charge_details_late = false;
        setup.service().settle(booking_id, false).await.unwrap();
        let row = setup.row(booking_id).await;
        assert_eq!(row["full_refund_due_at"].is_string(), full_refund, "{row}");
    }
}

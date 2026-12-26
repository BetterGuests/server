use std::sync::Arc;

use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::Error as PaymentError;
use super::fakes::{CaptureAnswer, FEE_CENTS, STAY_CENTS, Setup};
use crate::bookings::{self, DetailStore, PaymentState, PostgresBookingStore};
use crate::db;
use crate::notifications::JourneyStore;
use crate::pricing::{Dates, PostgresPricingStore, PricingService};
use crate::testing::{self, OwnJourneys};

#[tokio::test]
async fn a_paid_place_opens_a_checkout_that_only_holds_the_card() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking = setup.start_paying(20).await;

    assert_eq!(booking.status, bookings::Status::AwaitingPayment);
    let (session_id, session) = setup.world().session_of(booking.id);
    assert_eq!(
        booking.checkout_url,
        format!("https://checkout.stripe.com/c/{session_id}")
    );
    let trip = format!("https://app.example.com/trips/{}", booking.id);
    let booking_id = booking.id.to_string();
    let host_account = format!("acct_{}", setup.host_id.simple());
    let (amount, fee) = (STAY_CENTS.to_string(), FEE_CENTS.to_string());
    for (field, value) in [
        ("mode", "payment"),
        ("payment_intent_data[capture_method]", "manual"),
        ("payment_intent_data[application_fee_amount]", &fee),
        (
            "payment_intent_data[transfer_data][destination]",
            &host_account,
        ),
        ("payment_intent_data[metadata][booking_id]", &booking_id),
        ("metadata[booking_id]", &booking_id),
        ("allowed_payment_method_types[0]", "card"),
        ("wallet_options[link][display]", "never"),
        (
            "custom_text[submit][message]",
            "Your card will be held, and charged only if the host accepts your request.",
        ),
        ("line_items[0][price_data][unit_amount]", &amount),
        ("line_items[0][price_data][currency]", "usd"),
        ("success_url", &trip),
        ("cancel_url", &trip),
    ] {
        assert_eq!(session.form[field], value, "{field}");
    }
    assert!(!session.form.contains_key("payment_method_types[0]"));
    let minutes_open =
        (session.form["expires_at"].parse::<i64>().unwrap() - chrono::Utc::now().timestamp()) / 60;
    assert!((30..=31).contains(&minutes_open), "{minutes_open}");

    let row = setup.row(booking.id).await;
    assert_eq!(
        (&row["amount_cents"], &row["fee_cents"], &row["currency"]),
        (&json!(STAY_CENTS), &json!(FEE_CENTS), &json!("usd"))
    );
    assert_eq!(row["checkout_session_id"], json!(session_id));
    assert_eq!(
        (&row["lease"], &row["requested_at"]),
        (&Value::Null, &Value::Null)
    );
}

#[tokio::test]
async fn a_guest_who_comes_back_continues_the_same_checkout() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let first = setup.start_paying(20).await;
    let again = setup.start_paying(20).await;
    assert_eq!(
        (again.id, &again.checkout_url),
        (first.id, &first.checkout_url)
    );
    let continued = setup
        .bookings()
        .continue_checkout(setup.guest_id, first.id)
        .await
        .unwrap();
    assert_eq!(continued, first.checkout_url);
    assert_eq!(setup.calls("POST", "/checkout/sessions"), 1);

    for stranger in [setup.host_id, testing::signed_up_account(&setup.pool).await] {
        assert!(matches!(
            setup.bookings().continue_checkout(stranger, first.id).await,
            Err(bookings::Error::BookingNotFound)
        ));
    }

    setup.world().end_session(first.id);
    assert!(matches!(
        setup
            .bookings()
            .continue_checkout(setup.guest_id, first.id)
            .await,
        Err(bookings::Error::CheckoutEnded)
    ));
    assert_eq!(setup.statuses(first.id).await, ("cancelled", "released"));
    let fresh = setup.start_paying(20).await;
    assert_ne!(fresh.id, first.id);
}

#[tokio::test]
async fn a_checkout_that_cannot_open_leaves_the_dates_free() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.world().refuse_checkout = true;
    let refused = setup
        .bookings()
        .create_booking(setup.guest_id, setup.stay(20))
        .await;
    assert!(
        matches!(refused, Err(bookings::Error::CheckoutUnavailable)),
        "{refused:?}"
    );
    setup.world().refuse_checkout = false;
    let other_guest = testing::signed_up_account(&setup.pool).await;
    setup
        .bookings()
        .create_booking(other_guest, setup.stay(20))
        .await
        .expect("the dates are free again");
}

#[tokio::test]
async fn the_host_sees_nothing_until_the_hold_succeeds() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let store = PostgresBookingStore::new(setup.pool.clone());
    let journeys = OwnJourneys::new(setup.pool.clone(), setup.host_id);
    let host_rows = async || -> i64 {
        let mut tx = db::user_tx(&setup.pool, setup.host_id).await.unwrap();
        sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM app.bookings) + (SELECT count(*) FROM app.guest_payments)",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap()
    };
    let dates_taken = async || -> i64 {
        let mut tx = db::public_tx(&setup.pool).await.unwrap();
        sqlx::query_scalar("SELECT count(*) FROM app.listing_booked_dates($1, current_date, 10)")
            .bind(setup.listing_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap()
    };

    let booking_id = setup.start_paying(20).await.id;
    setup.service().settle(booking_id, false).await.unwrap();
    assert_eq!(
        setup.statuses(booking_id).await,
        ("awaiting_payment", "awaiting_card")
    );
    assert_eq!(host_rows().await, 0);
    assert!(
        store
            .list_requests_for_host(setup.host_id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        store.get(setup.host_id, booking_id).await,
        Err(bookings::Error::BookingNotFound)
    ));
    assert!(matches!(
        setup.bookings().approve(setup.host_id, booking_id).await,
        Err(bookings::Error::BookingNotFound)
    ));
    assert!(journeys.journeys(Uuid::nil(), 10).await.unwrap().is_empty());
    assert!(setup.outside.told(setup.host_id).is_empty());
    assert_eq!(dates_taken().await, 1, "the dates are held for the guest");
    let other_guest = testing::signed_up_account(&setup.pool).await;
    let taken = setup
        .bookings()
        .create_booking(other_guest, setup.stay(20))
        .await;
    assert!(
        matches!(taken, Err(bookings::Error::BookingOverlaps)),
        "{taken:?}"
    );

    setup.world().place_hold(booking_id);
    setup
        .run(
            "UPDATE app.guest_payments SET checked_at = now() - interval '4 seconds' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    let mine = setup
        .bookings()
        .get(setup.guest_id, booking_id)
        .await
        .unwrap();
    assert_eq!(mine.payment, Some(PaymentState::CardHeld));
    assert_eq!(setup.statuses(booking_id).await, ("requested", "held"));
    assert!(setup.row(booking_id).await["requested_at"].is_string());
    assert_eq!(host_rows().await, 2);
    assert_eq!(
        store
            .list_requests_for_host(setup.host_id)
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(journeys.journeys(Uuid::nil(), 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn approving_twice_at_once_charges_once() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    let bookings = setup.bookings();
    let service = setup.service();
    let (first, second, _, _) = tokio::join!(
        bookings.approve(setup.host_id, booking_id),
        bookings.approve(setup.host_id, booking_id),
        service.settle(booking_id, false),
        service.settle(booking_id, false),
    );

    assert!(first.is_ok() || second.is_ok(), "{first:?} {second:?}");
    setup.service().settle(booking_id, false).await.unwrap();
    assert_eq!(setup.statuses(booking_id).await, ("confirmed", "paid"));
    assert_eq!(setup.world().charges, 1);
    assert_eq!(setup.calls("POST", "/capture"), 1);
    assert!(
        setup
            .stripe
            .received()
            .iter()
            .any(|request| request.target.contains("latest_charge.balance_transaction")),
        "Stripe leaves the charge time out unless it is asked for"
    );
    let row = setup.row(booking_id).await;
    assert!(row["charge_id"].is_string() && row["transfer_id"].is_string());
    assert_eq!(row["full_refund_due_at"], Value::Null);
}

#[tokio::test]
async fn an_unknown_capture_answer_is_looked_up_and_never_charged_twice() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    for (days, lost, tries) in [
        (20, CaptureAnswer::LostAfterTheCharge, 1),
        (30, CaptureAnswer::LostBeforeTheCharge, 2),
    ] {
        let booking_id = setup.request(days).await;
        let (charges, captures) = (setup.world().charges, setup.calls("POST", "/capture"));
        setup.world().captures.push_back(lost);
        let approved = setup
            .bookings()
            .approve(setup.host_id, booking_id)
            .await
            .unwrap();
        assert_eq!(approved.payment, Some(PaymentState::Paid), "{lost:?}");
        assert_eq!(setup.world().charges - charges, 1, "{lost:?}");
        assert_eq!(
            setup.calls("POST", "/capture") - captures,
            tries,
            "{lost:?}"
        );
    }

    let booking_id = setup.request(40).await;
    let charges = setup.world().charges;
    setup.world().down = true;
    let approved = setup
        .bookings()
        .approve(setup.host_id, booking_id)
        .await
        .unwrap();
    assert_eq!(approved.payment, Some(PaymentState::Charging));
    assert_eq!(setup.world().charges, charges);
    setup.world().down = false;
    setup.service().check_open_payments().await.unwrap();
    setup.until(booking_id, ("confirmed", "paid")).await;
    assert_eq!(setup.world().charges - charges, 1);
}

#[tokio::test]
async fn a_refused_charge_ends_the_booking_and_tells_both_sides() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    for (days, answer, payment) in [
        (20, CaptureAnswer::Refused, "released"),
        (40, CaptureAnswer::RefusedAndHoldLost, "failed"),
        (30, CaptureAnswer::HoldGone, "failed"),
    ] {
        let booking_id = setup.request(days).await;
        setup.world().captures.push_back(answer);
        let approved = setup.bookings().approve(setup.host_id, booking_id).await;
        assert!(
            matches!(approved, Err(bookings::Error::PaymentFailed)),
            "{approved:?}"
        );
        assert_eq!(setup.statuses(booking_id).await, ("cancelled", payment));
        assert_eq!(
            setup.row(booking_id).await["cancelled_by"],
            json!("payment_failed")
        );
        for account_id in [setup.guest_id, setup.host_id] {
            assert!(
                setup
                    .outside
                    .told(account_id)
                    .contains(&"cancelled".to_owned()),
                "{answer:?}"
            );
        }
        let mine = setup
            .bookings()
            .get(setup.guest_id, booking_id)
            .await
            .unwrap();
        assert_eq!(mine.payment, Some(PaymentState::Failed));
    }
    assert_eq!(setup.world().charges, 0);
    let paused: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.listing_suspensions WHERE listing_id = $1")
            .bind(setup.listing_id)
            .fetch_one(&setup.admin)
            .await
            .unwrap();
    assert_eq!(paused, 0);
}

#[tokio::test]
async fn the_host_fee_is_not_also_charged_to_the_saved_card() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let paid = setup.paid(20).await;
    assert!(setup.outside.saved_card_charges.lock().unwrap().is_empty());

    let mut tx = db::user_tx(&setup.pool, setup.host_id).await.unwrap();
    let hold: bool = sqlx::query_scalar("SELECT pays_here FROM app.bookings WHERE id = $1")
        .bind(paid)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert!(hold);
}

#[tokio::test]
async fn an_old_client_is_refused_with_no_row_left() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let mut old = setup.stay(20);
    old.can_take_payment = false;
    let refused = setup.bookings().create_booking(setup.guest_id, old).await;
    let message = refused.expect_err("an old client cannot pay").to_string();
    assert_eq!(message, "Update the app to book this place");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM app.bookings WHERE listing_id = $1")
        .bind(setup.listing_id)
        .fetch_one(&setup.admin)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    assert!(setup.stripe.received().is_empty());
}

#[tokio::test]
async fn unpaid_places_behave_as_before() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let quoted = async |on: bool| {
        let stay = setup.stay(20);
        let quote = PricingService::new(Arc::new(PostgresPricingStore::new(setup.pool.clone())))
            .with_guest_payments(Arc::new(setup.service_when(on)))
            .quote(
                setup.listing_id,
                Dates {
                    from: stay.starts_on,
                    to: stay.ends_on,
                },
            )
            .await
            .unwrap();
        serde_json::to_value(quote).unwrap()
    };
    assert_eq!(quoted(true).await["pays_here"], json!(true));
    assert!(quoted(false).await.get("pays_here").is_none());

    for (days, on, ready) in [(20, false, true), (30, true, false)] {
        setup
            .run(
                "UPDATE app.host_stripe_accounts SET details_needed = true WHERE host_id = $1",
                if ready { Uuid::nil() } else { setup.host_id },
            )
            .await;
        let mut input = setup.stay(days);
        input.can_take_payment = false;
        let bookings = setup.bookings_when(on);
        let booking = bookings
            .create_booking(setup.guest_id, input)
            .await
            .unwrap();
        let mut reply = serde_json::to_value(&booking).unwrap();
        let detail = PostgresBookingStore::new(setup.pool.clone())
            .get(setup.host_id, booking.id)
            .await
            .unwrap();
        let detail = serde_json::to_value(&detail).unwrap();
        for added in ["pays_here", "requested_at", "checkout_url", "payment"] {
            assert!(reply.get(added).is_none(), "{added}: {reply}");
            assert!(detail.get(added).is_none(), "{added}: {detail}");
        }
        assert_eq!(reply["status"].take(), json!("requested"));
        let payments: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.guest_payments WHERE booking_id = $1")
                .bind(booking.id)
                .fetch_one(&setup.admin)
                .await
                .unwrap();
        assert_eq!(payments, 0);
        let blocked = bookings.approve(setup.host_id, booking.id).await;
        assert!(
            matches!(blocked, Err(bookings::Error::HostBillingRequired)),
            "the saved card is still required: {blocked:?}"
        );
    }
    assert!(setup.stripe.received().is_empty());
}

#[tokio::test]
async fn every_event_sent_twice_changes_nothing_the_second_time() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let receiver = setup.receiver();
    let twice = async |kind: &str, booking_id: Uuid, wanted: (&'static str, &'static str)| {
        let event_id = format!("evt_{}", Uuid::new_v4().simple());
        let sent = setup.deliver(&receiver, &event_id, kind, booking_id).await;
        assert_eq!(sent, StatusCode::OK, "{kind}");
        assert_eq!(setup.statuses(booking_id).await, wanted, "{kind}");
        let first = setup.settled_row(booking_id).await;
        let charges = setup.world().charges;
        let copy = format!("{event_id}_copy");
        for repeated in [&event_id, &copy] {
            let sent = setup.deliver(&receiver, repeated, kind, booking_id).await;
            assert_eq!(sent, StatusCode::OK, "{kind} again");
            assert_eq!(setup.settled_row(booking_id).await, first, "{kind} again");
        }
        assert_eq!(setup.world().charges, charges, "{kind} again");
    };

    let held = setup.start_paying(20).await.id;
    setup.world().place_hold(held);
    twice("checkout.session.completed", held, ("requested", "held")).await;
    twice(
        "payment_intent.amount_capturable_updated",
        held,
        ("requested", "held"),
    )
    .await;
    setup.world().down = true;
    setup.bookings().approve(setup.host_id, held).await.unwrap();
    setup.world().down = false;
    setup.world().charge(held);
    twice("payment_intent.succeeded", held, ("confirmed", "paid")).await;

    let ended = setup.start_paying(30).await.id;
    setup.world().end_session(ended);
    twice("checkout.session.expired", ended, ("cancelled", "released")).await;

    let declined_card = setup.start_paying(40).await.id;
    setup.world().place_hold(declined_card);
    twice(
        "payment_intent.payment_failed",
        declined_card,
        ("requested", "held"),
    )
    .await;
    setup
        .bookings()
        .decline(setup.host_id, declined_card, "")
        .await
        .unwrap();
    twice(
        "payment_intent.canceled",
        declined_card,
        ("declined", "released"),
    )
    .await;
}

#[tokio::test]
async fn two_servers_cannot_work_on_one_payment_at_once() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.start_paying(20).await.id;
    setup.world().place_hold(booking_id);
    setup
        .run(
            "UPDATE app.guest_payments SET lease = gen_random_uuid(), leased_until = now() + interval '1 minute' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    assert!(matches!(
        setup.service().settle(booking_id, false).await,
        Err(PaymentError::Busy)
    ));
    assert_eq!(
        setup.statuses(booking_id).await,
        ("awaiting_payment", "awaiting_card")
    );
    setup
        .run(
            "UPDATE app.guest_payments SET leased_until = now() - interval '1 second' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    setup.service().settle(booking_id, false).await.unwrap();
    assert_eq!(setup.statuses(booking_id).await, ("requested", "held"));
}

#[tokio::test]
async fn a_finished_stay_is_still_charged_or_ends_as_payment_failed() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let store = OwnJourneys::new(setup.pool.clone(), setup.host_id);
    let approve_while_down = async |days: u64| -> Uuid {
        let booking_id = setup.request(days).await;
        setup.world().down = true;
        setup
            .bookings()
            .approve(setup.host_id, booking_id)
            .await
            .unwrap();
        setup.end_the_stay(booking_id).await;
        assert_eq!(setup.statuses(booking_id).await, ("confirmed", "held"));
        setup.world().down = false;
        booking_id
    };

    let charged = approve_while_down(20).await;
    setup.service().settle(charged, false).await.unwrap();
    assert_eq!(setup.statuses(charged).await, ("confirmed", "paid"));
    setup.end_the_stay(charged).await;
    assert_eq!(setup.statuses(charged).await, ("completed", "paid"));

    let expired = approve_while_down(30).await;
    setup.world().move_intent(expired, "canceled");
    setup.service().settle(expired, false).await.unwrap();
    assert_eq!(setup.statuses(expired).await, ("cancelled", "released"));
    assert_eq!(
        setup.row(expired).await["cancelled_by"],
        json!("payment_failed")
    );
    for account_id in [setup.guest_id, setup.host_id] {
        assert!(
            setup
                .outside
                .told(account_id)
                .contains(&"cancelled".to_owned())
        );
    }
    assert!(
        store
            .journeys(Uuid::nil(), 10)
            .await
            .unwrap()
            .iter()
            .any(|journey| journey.booking_id == expired),
        "the notices still go out days after the stay"
    );
}

#[tokio::test]
async fn approving_while_payments_are_paused_changes_nothing() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    let approve_with = async |on: bool, may_use_stripe: bool| {
        let refused = setup
            .bookings_with(setup.service_with(on, may_use_stripe))
            .approve(setup.host_id, booking_id)
            .await
            .expect_err("payments are paused");
        assert_eq!(refused.to_string(), "Payments are paused. Try again later.");
        assert_eq!(setup.statuses(booking_id).await, ("requested", "held"));
    };
    approve_with(true, false).await;
    approve_with(false, true).await;
    setup
        .run(
            "UPDATE app.host_stripe_accounts SET details_needed = true WHERE host_id = $1",
            setup.host_id,
        )
        .await;
    approve_with(true, true).await;
    assert_eq!(setup.calls("POST", "/capture"), 0);

    let without_stripe = setup.bookings_with(setup.service_with(false, false));
    without_stripe
        .decline(setup.host_id, booking_id, "")
        .await
        .unwrap();
    assert_eq!(setup.statuses(booking_id).await, ("declined", "held"));
    setup
        .service_when(false)
        .check_open_payments()
        .await
        .unwrap();
    setup.until(booking_id, ("declined", "released")).await;
    assert_eq!(setup.world().charges, 0);
}

#[tokio::test]
async fn a_guest_cannot_back_out_unseen_while_stripe_cannot_be_reached() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.start_paying(20).await.id;
    let refused = setup
        .bookings_with(setup.service_with(false, false))
        .cancel(setup.guest_id, booking_id)
        .await;
    assert!(
        matches!(refused, Err(bookings::Error::PaymentsPaused)),
        "{refused:?}"
    );
    assert_eq!(
        setup.statuses(booking_id).await,
        ("awaiting_payment", "awaiting_card")
    );
}

#[tokio::test]
async fn a_paused_host_account_is_retried_and_never_blamed_on_the_card() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    setup.world().host_paused = true;
    let approved = setup
        .bookings()
        .approve(setup.host_id, booking_id)
        .await
        .unwrap();
    assert_eq!(approved.payment, Some(PaymentState::Charging));
    assert_eq!(setup.statuses(booking_id).await, ("confirmed", "capturing"));
    let row = setup.row(booking_id).await;
    assert_eq!(row["cancelled_by"], Value::Null);
    assert!(row["last_error"].is_string(), "{row}");
    assert!(
        !setup
            .outside
            .told(setup.guest_id)
            .contains(&"cancelled".to_owned())
    );

    setup.world().host_paused = false;
    setup.service().settle(booking_id, false).await.unwrap();
    assert_eq!(setup.statuses(booking_id).await, ("confirmed", "paid"));
    assert_eq!(setup.world().charges, 1);
}

#[tokio::test]
async fn a_charge_stripe_says_to_try_later_is_retried_and_never_ends_the_booking() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    setup
        .world()
        .captures
        .extend([CaptureAnswer::TryAgainLater; 2]);
    let approved = setup
        .bookings()
        .approve(setup.host_id, booking_id)
        .await
        .unwrap();
    assert_eq!(approved.payment, Some(PaymentState::Charging));
    assert_eq!(setup.statuses(booking_id).await, ("confirmed", "capturing"));
    assert_eq!(setup.row(booking_id).await["cancelled_by"], Value::Null);
    assert_eq!(setup.world().charges, 0);

    setup.service().check_open_payments().await.unwrap();
    setup.until(booking_id, ("confirmed", "paid")).await;
    assert_eq!(setup.world().charges, 1);
}

#[tokio::test]
async fn a_host_who_stops_being_ready_cannot_confirm_a_paid_booking() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    let store = PostgresBookingStore::new(setup.pool.clone());
    let decide = async |next: bookings::Status| {
        store
            .decide(setup.host_id, booking_id, next, "", chrono::Utc::now())
            .await
    };
    setup
        .run(
            "UPDATE app.host_stripe_accounts SET details_needed = true WHERE host_id = $1",
            setup.host_id,
        )
        .await;
    let refused = decide(bookings::Status::Confirmed).await;
    assert!(
        matches!(refused, Err(bookings::Error::PaymentsPaused)),
        "{refused:?}"
    );
    assert_eq!(setup.statuses(booking_id).await, ("requested", "held"));

    setup
        .run(
            "UPDATE app.host_stripe_accounts SET details_needed = false WHERE host_id = $1",
            setup.host_id,
        )
        .await;
    decide(bookings::Status::Confirmed).await.unwrap();
    assert_eq!(setup.statuses(booking_id).await, ("confirmed", "held"));
    let again = decide(bookings::Status::Confirmed).await;
    assert!(
        matches!(again, Err(bookings::Error::NotAwaitingApproval)),
        "{again:?}"
    );
}

#[tokio::test]
async fn an_unexpected_state_is_reported_and_named() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    setup.world().move_intent(booking_id, "processing");
    let reported = setup
        .service()
        .settle(booking_id, false)
        .await
        .expect_err("an unexpected state is reported")
        .to_string();
    assert!(reported.contains("processing"), "{reported}");
    let row = setup.row(booking_id).await;
    assert!(
        row["last_error"].as_str().unwrap().contains("processing"),
        "{row}"
    );
    assert_eq!(setup.statuses(booking_id).await, ("requested", "held"));
}

#[tokio::test]
async fn a_late_transfer_reference_is_read_again_until_it_is_saved() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    setup.world().charge_details_late = true;
    setup
        .bookings()
        .approve(setup.host_id, booking_id)
        .await
        .unwrap();
    assert_eq!(setup.statuses(booking_id).await, ("confirmed", "paid"));
    let row = setup.row(booking_id).await;
    assert_eq!(
        (&row["transfer_id"], &row["charged_at"]),
        (&Value::Null, &Value::Null)
    );
    setup.service().settle(booking_id, false).await.unwrap();
    setup
        .run(
            "UPDATE app.guest_payments SET paid_at = now() - interval '2 hours' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    assert!(
        setup.service().settle(booking_id, false).await.is_err(),
        "missing for over an hour is reported"
    );

    setup.world().charge_details_late = false;
    setup.service().check_open_payments().await.unwrap();
    let row = setup.row(booking_id).await;
    assert!(row["transfer_id"].is_string() && row["charged_at"].is_string());
    assert_eq!(row["is_open"], json!(false));
    assert_eq!(setup.world().charges, 1);
}

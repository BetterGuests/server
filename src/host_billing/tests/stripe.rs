use chrono::DateTime;
use uuid::{Uuid, uuid};

use super::super::*;
use super::fake_stripe::*;

const HOST: Uuid = uuid!("11111111-1111-1111-1111-111111111111");
const BOOKING: Uuid = uuid!("22222222-2222-2222-2222-222222222222");
const SUCCEEDED: &str = r#"{"id":"pi_1","status":"succeeded"}"#;

fn account() -> Account {
    Account {
        host_id: HOST,
        stripe_customer_id: "cus_1".to_owned(),
        payment_method_id: "pm_1".to_owned(),
        ..Account::default()
    }
}

fn charge() -> Charge {
    Charge {
        host_id: HOST,
        booking_id: BOOKING,
        amount_cents: 4030,
        currency: "usd".to_owned(),
        created_at: DateTime::from_timestamp(1_700_000_600, 5),
        ..Charge::default()
    }
}

fn error_body(kind: &str) -> String {
    format!(r#"{{"error":{{"type":"{kind}","message":"no"}}}}"#)
}

#[tokio::test]
async fn only_a_clear_no_from_stripe_counts_as_a_decline() {
    for (name, answer, unknown) in [
        ("declined card", reply(402, error_body("card_error")), false),
        (
            "refused request",
            reply(400, error_body("invalid_request_error")),
            false,
        ),
        (
            "same key in use",
            reply(409, error_body("idempotency_error")),
            true,
        ),
        (
            "key reused",
            reply(400, error_body("idempotency_error")),
            true,
        ),
        (
            "any conflict",
            reply(409, error_body("invalid_request_error")),
            true,
        ),
        (
            "stripe had a fault",
            reply(500, error_body("api_error")),
            true,
        ),
        ("unreadable refusal", reply(402, "<html>"), true),
        ("refusal without an error", reply(400, "{}"), true),
        ("unreadable success", reply(200, "<html>"), true),
        ("array success", reply(200, "[]"), true),
        ("connection dropped", Answer::Drop, true),
    ] {
        let stripe = FakeStripe::start(move |_, _| answer.clone()).await;
        let outcome = stripe
            .gateway()
            .with_max_network_retries(0)
            .charge_fee(&account(), &charge(), "key")
            .await;
        let error = outcome.expect_err(name);
        assert_eq!(error.is_outcome_unknown(), unknown, "{name}: {error}");
    }
}

#[tokio::test]
async fn error_text_matches_the_previous_server() {
    let stripe = FakeStripe::start(|_, index| {
        if index == 0 {
            Answer::Reply {
                status: 402,
                headers: vec![("Request-Id", "req_1")],
                body: r#"{"error":{"type":"card_error","code":"card_declined","decline_code":"generic_decline","message":"Your card was declined.","charge":"ch_1","doc_url":"https://x","param":"p","payment_intent":{"id":"pi_1","client_secret":"s"}}}"#.to_owned(),
            }
        } else {
            reply(500, r#"{"error":{"type":"api_error","message":"boom"}}"#)
        }
    })
    .await;
    let gateway = stripe.gateway();
    let declined = gateway
        .charge_fee(&account(), &charge(), "k")
        .await
        .unwrap_err();
    assert_eq!(
        declined.to_string(),
        r#"stripe charge host fee: {"charge":"ch_1","code":"card_declined","decline_code":"generic_decline","doc_url":"https://x","status":402,"message":"Your card was declined.","param":"p","request_id":"req_1","type":"card_error"}"#
    );
    let broken = gateway
        .charge_fee(&account(), &charge(), "k")
        .await
        .unwrap_err();
    assert_eq!(
        broken.to_string(),
        r#"stripe charge host fee: stripe did not say whether the card was charged: {"status":500,"message":"boom","type":"api_error"}"#
    );
}

#[tokio::test]
async fn an_unfinished_payment_is_not_a_charge() {
    let stripe =
        FakeStripe::start(|_, _| reply(200, r#"{"id":"pi_1","status":"requires_action"}"#)).await;
    let error = stripe
        .gateway()
        .charge_fee(&account(), &charge(), "k")
        .await
        .unwrap_err();
    assert!(matches!(error, Error::CardNeedsAnotherStep));
}

#[tokio::test]
async fn requests_match_the_previous_client_byte_for_byte() {
    let stripe = FakeStripe::start(|request, _| {
        if request.target.starts_with("/v1/setup_intents/") {
            reply(
                200,
                r#"{"id":"seti_1","status":"succeeded","customer":"cus_1","payment_method":{"id":"pm_1","card":{"brand":"visa","last4":"4242","exp_month":4,"exp_year":2031}}}"#,
            )
        } else if request.target.starts_with("/v1/setup_intents") {
            reply(200, r#"{"id":"seti_1","client_secret":"secret_1"}"#)
        } else {
            reply(200, SUCCEEDED)
        }
    })
    .await;
    let gateway = stripe.gateway();
    gateway.create_customer(HOST).await.unwrap();
    assert_eq!(
        gateway.create_setup_intent("cus_1").await.unwrap(),
        "secret_1"
    );
    let setup = gateway.completed_setup("seti 1/?&x=.~").await.unwrap();
    assert_eq!(setup.customer_id, "cus_1");
    assert_eq!(setup.payment_method_id, "pm_1");
    assert_eq!(
        setup.card,
        Card {
            brand: "visa".to_owned(),
            last4: "4242".to_owned(),
            exp_month: 4,
            exp_year: 2031,
        }
    );
    let key = format!("host-fee-{BOOKING}-1");
    gateway
        .charge_fee(&account(), &charge(), &key)
        .await
        .unwrap();
    let one_off = OneOffCharge {
        host_id: HOST,
        listing_id: Uuid::nil(),
        amount_cents: 2495,
        currency: "usd".to_owned(),
        description: "Better Guests Spotlight boost, 30 days".to_owned(),
        reference: "boost-abc".to_owned(),
    };
    gateway
        .charge_once(&account(), &one_off, "one-off-boost-abc")
        .await
        .unwrap();
    gateway.refund("pi_1", "host-fee-refund-x").await.unwrap();

    let received = stripe.received();
    let sent: Vec<(&str, &str, &str)> = received
        .iter()
        .map(|request| {
            (
                request.method.as_str(),
                request.target.as_str(),
                request.body.as_str(),
            )
        })
        .collect();
    assert_eq!(
        sent,
        [
            (
                "POST",
                "/v1/customers",
                "metadata[host_id]=11111111-1111-1111-1111-111111111111"
            ),
            (
                "POST",
                "/v1/setup_intents",
                "customer=cus_1&payment_method_types[0]=card&usage=off_session"
            ),
            (
                "GET",
                "/v1/setup_intents/seti+1%2F%3F%26x%3D.~?expand[0]=payment_method",
                ""
            ),
            (
                "POST",
                "/v1/payment_intents",
                "amount=4030&confirm=true&currency=usd&customer=cus_1&description=Better+Guests+booking+fee&metadata[booking_id]=22222222-2222-2222-2222-222222222222&metadata[host_id]=11111111-1111-1111-1111-111111111111&payment_method=pm_1&off_session=true"
            ),
            (
                "POST",
                "/v1/payment_intents",
                "amount=2495&confirm=true&currency=usd&customer=cus_1&description=Better+Guests+Spotlight+boost%2C+30+days&metadata[host_id]=11111111-1111-1111-1111-111111111111&metadata[reference]=boost-abc&payment_method=pm_1&off_session=true"
            ),
            ("POST", "/v1/refunds", "payment_intent=pi_1"),
        ]
    );
    for request in &received {
        assert_eq!(request.header("authorization"), "Bearer sk_test_fake");
        assert_eq!(request.header("stripe-version"), "2025-08-27.basil");
        assert_eq!(
            request.header("content-type"),
            "application/x-www-form-urlencoded"
        );
    }
    let keys: Vec<&str> = received
        .iter()
        .map(|request| request.header("idempotency-key"))
        .collect();
    assert_eq!(keys[0], format!("host-customer-{HOST}"));
    assert!(
        keys[1]
            .split_once('_')
            .is_some_and(|(nanos, suffix)| { nanos.parse::<u128>().is_ok() && suffix.len() == 6 })
    );
    assert_eq!(
        keys[2..],
        ["", key.as_str(), "one-off-boost-abc", "host-fee-refund-x"]
    );
}

#[tokio::test]
async fn find_fee_returns_only_this_bookings_paid_fee_across_pages() {
    let stripe = FakeStripe::start(|request, _| {
        let paid = format!(r#""metadata":{{"booking_id":"{BOOKING}"}}"#);
        if request.target.contains("starting_after=") {
            reply(
                200,
                format!(
                    r#"{{"has_more":true,"data":[{{"id":"pi_paid","status":"succeeded",{paid}}}]}}"#
                ),
            )
        } else {
            reply(
                200,
                format!(
                    r#"{{"object":"list","has_more":true,"data":[
                    {{"id":"pi_other","status":"succeeded","metadata":{{"booking_id":"{HOST}"}}}},
                    {{"id":"pi_declined","status":"requires_payment_method",{paid}}}]}}"#
                ),
            )
        }
    })
    .await;
    let fee = stripe
        .gateway()
        .find_fee(&account(), &charge())
        .await
        .unwrap();
    assert_eq!(fee.unwrap().payment_intent_id, "pi_paid");
    let received = stripe.received();
    let targets: Vec<&str> = received
        .iter()
        .map(|request| request.target.as_str())
        .collect();
    assert_eq!(
        targets,
        [
            "/v1/payment_intents?limit=100&created[gte]=1700000000&customer=cus_1",
            "/v1/payment_intents?limit=100&created[gte]=1700000000&customer=cus_1&starting_after=pi_declined",
        ]
    );
    assert!(
        received
            .iter()
            .all(|request| request.header("idempotency-key").is_empty())
    );
}

#[tokio::test]
async fn a_failed_later_page_is_an_error_and_never_means_no_fee() {
    let stripe = FakeStripe::start(|_, index| {
        if index == 0 {
            reply(
                200,
                r#"{"has_more":true,"data":[{"id":"pi_a","status":"canceled"}]}"#,
            )
        } else {
            reply(500, error_body("api_error"))
        }
    })
    .await;
    let error = stripe
        .gateway()
        .find_fee(&account(), &charge())
        .await
        .unwrap_err();
    assert!(error.to_string().starts_with("stripe find host fee: "));
}

#[tokio::test]
async fn dropped_connections_are_retried_twice_with_the_same_key() {
    let stripe = FakeStripe::start(|_, _| Answer::Drop).await;
    let gateway = stripe.gateway();
    let error = gateway
        .charge_fee(&account(), &charge(), "same-key")
        .await
        .unwrap_err();
    assert!(error.is_outcome_unknown());
    let received = stripe.received();
    assert_eq!(received.len(), 3);
    assert!(
        received
            .iter()
            .all(|request| request.header("idempotency-key") == "same-key"
                && request.body == received[0].body)
    );
    gateway.create_setup_intent("cus_1").await.unwrap_err();
    let received = stripe.received();
    assert_eq!(received.len(), 6);
    let automatic = received[3].header("idempotency-key");
    assert!(!automatic.is_empty());
    assert!(
        received[3..]
            .iter()
            .all(|request| request.header("idempotency-key") == automatic)
    );
}

#[tokio::test]
async fn retries_follow_the_previous_client() {
    for (name, answer, requests) in [
        ("unreadable fault", reply(500, "oops"), 3),
        (
            "lock timeout",
            reply(429, r#"{"error":{"type":"x","code":"lock_timeout"}}"#),
            3,
        ),
        ("rate limit", reply(429, error_body("x")), 1),
        (
            "fault with an error body",
            Answer::Reply {
                status: 500,
                headers: vec![("Stripe-Should-Retry", "true")],
                body: error_body("api_error"),
            },
            1,
        ),
        ("conflict", reply(409, error_body("idempotency_error")), 1),
        (
            "success that asks for a retry",
            Answer::Reply {
                status: 200,
                headers: vec![("Stripe-Should-Retry", "true")],
                body: SUCCEEDED.to_owned(),
            },
            3,
        ),
    ] {
        let stripe = FakeStripe::start(move |_, _| answer.clone()).await;
        let _ = stripe
            .gateway()
            .charge_fee(&account(), &charge(), "k")
            .await;
        assert_eq!(stripe.received().len(), requests, "{name}");
    }
}

#[tokio::test]
async fn a_retry_that_succeeds_is_a_charge() {
    let stripe = FakeStripe::start(|_, index| {
        if index == 0 {
            Answer::Drop
        } else {
            reply(200, SUCCEEDED)
        }
    })
    .await;
    let fee = stripe
        .gateway()
        .charge_fee(&account(), &charge(), "k")
        .await
        .unwrap();
    assert_eq!(fee.payment_intent_id, "pi_1");
}

#[tokio::test]
async fn an_already_refunded_charge_counts_as_refunded() {
    let stripe = FakeStripe::start(|_, index| {
        let code = if index == 0 {
            "charge_already_refunded"
        } else {
            "resource_missing"
        };
        reply(
            400,
            format!(r#"{{"error":{{"type":"invalid_request_error","code":"{code}"}}}}"#),
        )
    })
    .await;
    let gateway = stripe.gateway();
    gateway.refund("pi_1", "k").await.unwrap();
    let error = gateway.refund("pi_1", "k").await.unwrap_err();
    assert!(error.to_string().starts_with("stripe refund host fee: "));
}

#[tokio::test]
async fn an_unfinished_card_setup_is_refused() {
    for body in [
        r#"{"status":"requires_payment_method","customer":"cus_1","payment_method":"pm_1"}"#,
        r#"{"status":"succeeded","customer":"cus_1","payment_method":null}"#,
        r#"{"status":"succeeded","payment_method":"pm_1"}"#,
    ] {
        let stripe = FakeStripe::start(move |_, _| reply(200, body)).await;
        let outcome = stripe.gateway().completed_setup("seti_1").await;
        assert!(matches!(outcome, Err(Error::SetupNotComplete)), "{body}");
    }
}

#[tokio::test]
async fn a_processing_payment_is_neither_a_charge_nor_a_failure() {
    let booking = charge();
    let list = format!(
        r#"{{"data":[{{"id":"pi_1","status":"processing","metadata":{{"booking_id":"{}"}}}}],"has_more":false}}"#,
        booking.booking_id
    );
    let stripe = FakeStripe::start(move |request, _| {
        if request.target.starts_with("/v1/payment_intents?") {
            reply(200, list.clone())
        } else {
            reply(200, r#"{"id":"pi_1","status":"processing"}"#)
        }
    })
    .await;
    let gateway = stripe.gateway();

    let charged = gateway
        .charge_fee(&account(), &booking, "k")
        .await
        .unwrap_err();
    let looked_up = gateway.find_fee(&account(), &booking).await.unwrap_err();

    assert!(charged.is_outcome_unknown(), "{charged}");
    assert!(looked_up.is_outcome_unknown(), "{looked_up}");
}

#[tokio::test]
async fn only_a_card_problem_counts_as_a_refusal() {
    for (status, body, refused) in [
        (
            402,
            r#"{"error":{"type":"card_error","message":"declined"}}"#,
            true,
        ),
        (
            429,
            r#"{"error":{"type":"invalid_request_error","message":"slow down"}}"#,
            false,
        ),
        (
            401,
            r#"{"error":{"type":"invalid_request_error","message":"bad key"}}"#,
            false,
        ),
    ] {
        let stripe = FakeStripe::start(move |_, _| reply(status, body)).await;
        let error = stripe
            .gateway()
            .with_max_network_retries(0)
            .charge_fee(&account(), &charge(), "k")
            .await
            .unwrap_err();
        assert_eq!(error.is_card_refusal(), refused, "{status}");
    }
}

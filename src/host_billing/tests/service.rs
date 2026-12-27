use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::{get, post};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::*;
use super::fakes::*;
use crate::web::CurrentUser;

#[tokio::test]
async fn charge_is_ten_percent() {
    let test = fixture();
    let host_id = test.store.host_with_card();
    let booking_id = Uuid::new_v4();
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    assert_eq!(test.gateway.state().amounts, [4000]);
    assert_eq!(
        test.gateway.state().charges,
        [format!("host-fee-{booking_id}-1")]
    );
    assert_eq!(test.store.charge_of(booking_id).status, STATUS_CHARGED);
}

#[tokio::test]
async fn charge_twice_for_one_booking_charges_once() {
    let test = fixture();
    let host_id = test.store.host_with_card();
    let booking_id = Uuid::new_v4();
    for _ in 0..2 {
        test.service
            .charge(host_id, booking_id, 40000, "usd")
            .await
            .unwrap();
    }
    assert_eq!(test.gateway.state().charges.len(), 1);
}

#[tokio::test]
async fn failed_charge_holds_host_and_retry_clears_it() {
    let test = fixture();
    test.gateway.state().charge_error = Some("card declined");
    let host_id = test.store.host_with_card();
    let booking_id = Uuid::new_v4();
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    assert!(test.service.on_hold(host_id).await.unwrap());
    assert_eq!(
        test.store.charge_of(booking_id).failure_reason,
        "card declined"
    );
    test.gateway.state().charge_error = None;
    test.service.retry_failed().await.unwrap();
    assert!(!test.service.on_hold(host_id).await.unwrap());
    let charge = test.store.charge_of(booking_id);
    assert_eq!(charge.status, STATUS_CHARGED);
    assert_eq!(charge.attempts, 2);
    assert_eq!(
        test.gateway.state().charges,
        [format!("host-fee-{booking_id}-2")]
    );
}

#[tokio::test]
async fn charge_without_card_is_recorded_as_failed() {
    let test = fixture();
    let booking_id = Uuid::new_v4();
    test.service
        .charge(Uuid::new_v4(), booking_id, 40000, "usd")
        .await
        .unwrap();
    let charge = test.store.charge_of(booking_id);
    assert_eq!(charge.status, STATUS_FAILED);
    assert_eq!(charge.failure_reason, "add a card to continue");
    assert!(test.gateway.state().charges.is_empty());
}

#[tokio::test]
async fn reverse_refunds_once_and_marks_reversed() {
    let test = fixture();
    let host_id = test.store.host_with_card();
    let booking_id = Uuid::new_v4();
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    for _ in 0..2 {
        test.service.reverse(host_id, booking_id).await.unwrap();
    }
    assert_eq!(test.gateway.state().refunded.len(), 1);
    assert_eq!(
        test.gateway.state().refund_keys,
        [format!("host-fee-refund-{booking_id}")]
    );
    assert_eq!(test.store.charge_of(booking_id).status, STATUS_REVERSED);
}

#[tokio::test]
async fn finish_card_setup_rejects_another_customers_card() {
    let test = fixture();
    {
        let mut gateway = test.gateway.state();
        gateway.customer_id = "cus_1".to_owned();
        gateway.setup = CardSetup {
            customer_id: "cus_other".to_owned(),
            payment_method_id: "pm_x".to_owned(),
            ..CardSetup::default()
        };
    }
    let host_id = Uuid::new_v4();
    test.service.start_card_setup(host_id).await.unwrap();
    let outcome = test
        .service
        .finish_card_setup(host_id, "seti_1", true)
        .await;
    assert!(matches!(outcome, Err(Error::SetupMismatch)));
}

#[tokio::test]
async fn finish_card_setup_saves_card_and_retries_failed_fees() {
    let test = fixture();
    {
        let mut gateway = test.gateway.state();
        gateway.customer_id = "cus_1".to_owned();
        gateway.setup = CardSetup {
            customer_id: "cus_1".to_owned(),
            payment_method_id: "pm_new".to_owned(),
            card: Card {
                brand: "visa".to_owned(),
                last4: "4242".to_owned(),
                ..Card::default()
            },
            ..CardSetup::default()
        };
    }
    let host_id = Uuid::new_v4();
    test.service.start_card_setup(host_id).await.unwrap();
    let booking_id = Uuid::new_v4();
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    test.store.expire_claims();
    let summary = test
        .service
        .finish_card_setup(host_id, "seti_1", true)
        .await
        .unwrap();
    assert!(summary.has_card && !summary.on_hold);
    assert_eq!(test.store.charge_of(booking_id).status, STATUS_CHARGED);
}

#[tokio::test]
async fn one_off_charges_and_refunds_use_the_reference_as_their_key() {
    let test = fixture();
    let host_id = test.store.host_with_card();
    let charge = OneOffCharge {
        host_id,
        amount_cents: 2495,
        currency: "usd".to_owned(),
        reference: "boost-abc".to_owned(),
        ..OneOffCharge::default()
    };
    let intent = test.service.charge_once(&charge).await.unwrap();
    assert_eq!(intent, "pi_one-off-boost-abc");
    test.service
        .refund_once(&intent, "boost-abc")
        .await
        .unwrap();
    assert_eq!(
        test.gateway.state().refund_keys,
        ["one-off-refund-boost-abc"]
    );
}

#[tokio::test]
async fn a_summary_omits_the_card_until_one_is_saved() {
    let test = fixture();
    let summary = test.service.summary(Uuid::new_v4()).await.unwrap();
    assert_eq!(
        serde_json::to_string(&summary).unwrap(),
        r#"{"has_card":false,"on_hold":false}"#
    );
}

#[tokio::test]
async fn billing_routes_answer_like_the_previous_server() {
    let test = fixture();
    let router = Router::new()
        .route("/billing", get(summary))
        .route("/billing/setup", post(start_setup))
        .route("/billing/card", post(finish_setup))
        .with_state(Arc::new(test.service.clone()));
    let host_id = Uuid::new_v4();
    let call = async |method: &str, path: &str, user: Option<Uuid>, body: &str| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::from(body.to_owned()))
            .unwrap();
        if let Some(user) = user {
            request.extensions_mut().insert(CurrentUser(user));
        }
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    };

    assert_eq!(call("GET", "/billing", None, "").await.0, 401);
    for body in [
        "",
        "null",
        "{}",
        r#"{"setup_intent_id":"s","x":1}"#,
        "{} {}",
    ] {
        assert_eq!(
            call("POST", "/billing/card", Some(host_id), body).await,
            (
                400,
                "{\"error\":\"setup_intent_id is required\"}\n".to_owned()
            ),
            "{body}"
        );
    }
    let valid = r#"{"setup_intent_id":"seti_1"}"#;
    assert_eq!(
        call("POST", "/billing/card", Some(host_id), valid).await,
        (
            403,
            "{\"error\":\"that card setup belongs to another account\"}\n".to_owned()
        )
    );
    test.gateway.state().setup_secret = "secret".to_owned();
    assert_eq!(
        call("POST", "/billing/setup", Some(host_id), "").await,
        (200, "{\"client_secret\":\"secret\"}\n".to_owned())
    );
}

#[tokio::test]
async fn a_fee_too_small_for_a_card_never_holds_the_host() {
    let test = fixture();
    let host_id = test.store.host_with_card();
    let (tiny, smallest) = (Uuid::new_v4(), Uuid::new_v4());
    test.service
        .charge(host_id, tiny, 490, "usd")
        .await
        .unwrap();
    test.service
        .charge(host_id, smallest, 500, "usd")
        .await
        .unwrap();
    assert_eq!(test.gateway.state().amounts, [50]);
    let charge = test.store.charge_of(tiny);
    assert_eq!(
        (charge.status.as_str(), charge.amount_cents),
        (STATUS_CHARGED, 0)
    );
    assert!(!test.service.on_hold(host_id).await.unwrap());
}

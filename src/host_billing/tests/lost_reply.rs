use std::sync::Arc;
use std::time::Duration;

use tokio::sync::Notify;
use uuid::Uuid;

use super::super::*;
use super::fakes::*;

#[tokio::test]
async fn a_charge_whose_reply_was_lost_is_not_taken_again() {
    let test = fixture();
    test.gateway.state().lose_reply = true;
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    test.gateway.state().lose_reply = false;
    test.store.expire_claims();
    test.service.retry_failed().await.unwrap();
    assert_eq!(test.gateway.state().charges.len(), 1);
    let charge = test.store.charge_of(booking_id);
    assert_eq!(charge.status, STATUS_CHARGED);
    assert!(!charge.payment_intent_id.is_empty());
}

#[tokio::test]
async fn a_started_charge_always_finishes() {
    let test = fixture();
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    test.gateway.state().during_charge = Some(DuringCharge::Wait {
        started: started.clone(),
        release: release.clone(),
    });
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    let service = test.service.clone();
    let caller =
        tokio::spawn(async move { service.charge(host_id, booking_id, 40000, "usd").await });
    started.notified().await;
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(5), async {
        while test.store.charge_of(booking_id).status != STATUS_CHARGED {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the charge finished");
}

#[tokio::test]
async fn a_cancellation_during_a_charge_gives_the_money_back() {
    let test = fixture();
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    test.gateway.state().during_charge = Some(DuringCharge::Reverse(
        test.service.clone(),
        host_id,
        booking_id,
    ));
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    assert!(!test.gateway.state().refunded.is_empty());
    assert_eq!(test.store.charge_of(booking_id).status, STATUS_REVERSED);
}

#[tokio::test]
async fn cancelling_after_a_lost_reply_gives_the_money_back() {
    let test = fixture();
    test.gateway.state().lose_reply = true;
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    test.service.reverse(host_id, booking_id).await.unwrap();
    assert_eq!(test.gateway.state().refunded.len(), 1);
    assert_eq!(test.store.charge_of(booking_id).status, STATUS_REVERSED);
}

#[tokio::test]
async fn a_retry_during_a_charge_does_not_charge_again() {
    let test = fixture();
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    test.gateway.state().during_charge =
        Some(DuringCharge::RetryHost(test.service.clone(), host_id));
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    assert_eq!(test.gateway.state().charges.len(), 1);
}

#[tokio::test]
async fn no_new_charge_while_stripe_cannot_say_what_happened() {
    let test = fixture();
    test.gateway.state().charge_error = Some("card declined");
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    {
        let mut gateway = test.gateway.state();
        gateway.charge_error = None;
        gateway.find_error = Some("stripe is down");
    }
    test.service.retry_failed().await.unwrap();
    assert!(test.gateway.state().charges.is_empty());
    let charge = test.store.charge_of(booking_id);
    assert_eq!(charge.status, STATUS_FAILED);
    assert_eq!(
        charge.failure_reason,
        "check the earlier attempt: stripe is down"
    );
}

#[tokio::test]
async fn a_failed_refund_is_tried_again_until_it_works() {
    let test = fixture();
    test.gateway.state().refund_error = Some("stripe is down");
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    let failure = test.service.reverse(host_id, booking_id).await.unwrap_err();
    assert_eq!(failure.to_string(), "refund host fee: stripe is down");
    assert!(!test.service.on_hold(host_id).await.unwrap());
    test.gateway.state().refund_error = None;
    for _ in 0..2 {
        test.service.retry_refunds().await.unwrap();
    }
    assert_eq!(test.gateway.state().refunded.len(), 1);
}

#[tokio::test]
async fn a_crash_during_a_cancelled_charge_is_still_refunded() {
    let test = fixture();
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    let claim = Charge {
        booking_id,
        host_id,
        amount_cents: 4030,
        currency: "usd".to_owned(),
        attempts: 1,
        ..Charge::default()
    };
    assert!(test.store.claim_charge(&claim).await.unwrap());
    test.service.reverse(host_id, booking_id).await.unwrap();
    test.gateway
        .state()
        .taken
        .insert(booking_id, "pi_late".to_owned());
    test.service.retry_refunds().await.unwrap();
    assert_eq!(test.gateway.state().refunded, ["pi_late"]);
}

#[tokio::test]
async fn a_payment_still_processing_is_not_marked_as_failed() {
    let test = fixture();
    test.gateway.state().lose_reply = true;
    let (host_id, booking_id) = (test.store.host_with_card(), Uuid::new_v4());
    test.service
        .charge(host_id, booking_id, 40000, "usd")
        .await
        .unwrap();
    test.gateway.state().lose_reply = false;
    test.gateway.state().still_processing = true;
    test.store.expire_claims();

    test.service.retry_failed().await.unwrap();

    assert_eq!(test.gateway.state().charges.len(), 1);
    assert_eq!(test.store.charge_of(booking_id).failure_reason, "");
}

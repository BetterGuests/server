use chrono::TimeDelta;

use super::super::HostSees;
use super::fakes::{HOST_SHARE, Payouts};
use crate::guest_payments::tests::fakes::{FEE_CENTS, STAY_CENTS};

#[tokio::test]
async fn the_host_sees_when_how_much_and_our_fee() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.base.paid(20).await;
    let host_id = setup.base.host_id;
    let service = setup.service();
    let payout = service
        .payout_of(host_id, booking_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(payout.state, HostSees::Scheduled);
    assert_eq!(
        (payout.stay_cents, payout.fee_cents, payout.payout_cents),
        (STAY_CENTS, FEE_CENTS, HOST_SHARE)
    );
    let check_in: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT app.stay_check_in_at($1)")
            .bind(booking_id)
            .fetch_one(&setup.base.pool)
            .await
            .unwrap();
    assert_eq!(payout.due_at, check_in + TimeDelta::hours(24));
    let shown = serde_json::to_value(&payout).unwrap();
    assert_eq!(shown["state"], "scheduled");
    assert!(shown.get("sent_at").is_none());
}

#[tokio::test]
async fn the_host_is_told_when_the_payout_is_sent_and_sees_it_arrive() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.sent().await;
    assert_eq!(setup.shown(booking_id).await, HostSees::Sent);
    let told = setup.told("payout_sent").await;
    assert_eq!(told.len(), 1);
    assert!(told[0].starts_with("$359.70 is on its way"), "{told:?}");
    setup.base.world().host.move_payout(booking_id, "paid");
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.shown(booking_id).await, HostSees::Paid);
}

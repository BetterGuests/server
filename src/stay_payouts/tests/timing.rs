use super::fakes::{HOST_SHARE, Payouts};
use crate::guest_payments::tests::host_money::PayoutAnswer;

#[tokio::test]
async fn a_paid_stay_is_paid_out_once_for_exactly_the_hosts_share() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    assert_eq!(setup.row(booking_id).await["amount_cents"], HOST_SHARE);
    setup.service().check_payouts().await.unwrap();
    assert_eq!(setup.status(booking_id).await, "sent");
    setup
        .base
        .world()
        .host
        .move_payout(booking_id, "in_transit");
    let before = setup.settled_row(booking_id).await;
    for _ in 0..3 {
        setup.forget_the_last_check(booking_id).await;
        setup.service().check_payouts().await.unwrap();
        setup.service().settle(booking_id).await.unwrap();
    }
    assert_eq!(setup.settled_row(booking_id).await, before);
    let payouts = setup.payouts();
    assert_eq!(payouts.len(), 1);
    assert_eq!(payouts[0].amount, HOST_SHARE);
    assert_eq!(payouts[0].booking_id, booking_id.to_string());
    assert_eq!(
        payouts[0].account_id,
        format!("acct_{}", setup.base.host_id.simple())
    );
    assert_eq!(setup.times_asked_to_pay(), 1);
}

#[test]
fn a_thousand_dollar_stay_owes_the_host_899_70() {
    assert_eq!(
        100_000 - crate::guest_payments::fee_on(100_000),
        89_970,
        "the rule in money-rules.md"
    );
}

#[tokio::test]
async fn a_payout_is_due_24_hours_after_check_in_in_the_places_time_zone() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.base.paid(20).await;
    for time_zone in ["Pacific/Honolulu", "America/New_York"] {
        setup
            .check_in_was(booking_id, "23 hours 57 minutes", time_zone)
            .await;
        setup.service().settle(booking_id).await.unwrap();
        assert!(setup.payouts().is_empty(), "{time_zone}");
    }
    setup
        .check_in_was(booking_id, "24 hours 1 minute", "Pacific/Honolulu")
        .await;
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.payouts().len(), 1);
}

#[tokio::test]
async fn changing_the_check_in_time_after_arrival_does_not_bring_the_payout_forward() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.base.paid(20).await;
    setup
        .check_in_was(booking_id, "20 hours", "America/Phoenix")
        .await;
    assert!(!setup.is_listed_as_due(booking_id).await);
    setup
        .check_in_was(booking_id, "30 hours", "America/Phoenix")
        .await;
    setup.service().settle(booking_id).await.unwrap();
    assert!(setup.payouts().is_empty());
}

#[tokio::test]
async fn money_that_has_not_cleared_waits_and_is_not_a_failure() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    setup.base.world().host.uncleared.insert(booking_id);
    setup.service().settle(booking_id).await.unwrap();
    let row = setup.row(booking_id).await;
    assert_eq!(
        (row["status"].as_str(), row["waiting_for"].as_str()),
        (Some("waiting"), Some("clearing"))
    );
    assert_eq!(setup.times_asked_to_pay(), 0);
    assert!(setup.told("payout_setup_needed").await.is_empty());
    assert!(!setup.is_listed_as_due(booking_id).await);

    setup.forget_the_last_check(booking_id).await;
    assert!(setup.is_listed_as_due(booking_id).await);
    setup.base.world().host.uncleared.clear();
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "sent");
}

#[tokio::test]
async fn one_stay_never_spends_the_money_of_another() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let (cleared, uncleared) = setup.due_and_earlier().await;
    setup.base.world().host.uncleared.insert(uncleared);
    setup.service().settle(uncleared).await.unwrap();
    assert!(setup.payouts().is_empty(), "its own money has not cleared");
    assert_eq!(setup.row(uncleared).await["waiting_for"], "clearing");
    setup.service().settle(cleared).await.unwrap();
    assert_eq!(setup.payouts().len(), 1);
    assert_eq!(setup.payouts()[0].booking_id, cleared.to_string());
}

#[tokio::test]
async fn two_stays_of_one_host_are_paid_their_own_amounts() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let (first, second) = setup.due_and_earlier().await;
    let service = setup.service();
    let (one, two) = tokio::join!(service.settle(first), service.settle(second));
    one.unwrap();
    two.unwrap();
    let mut paid: Vec<(String, i64)> = setup
        .payouts()
        .into_iter()
        .map(|payout| (payout.booking_id, payout.amount))
        .collect();
    paid.sort();
    let mut wanted = [
        (first.to_string(), HOST_SHARE),
        (second.to_string(), HOST_SHARE),
    ];
    wanted.sort();
    assert_eq!(paid, wanted);
}

#[tokio::test]
async fn a_balance_too_low_for_cleared_money_is_reported_as_a_shortfall() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    setup.base.world().host.taken_from_balance = 1;
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.row(booking_id).await["waiting_for"], "shortfall");
    assert_eq!(setup.times_asked_to_pay(), 0);

    setup.base.world().host.taken_from_balance = 0;
    setup
        .base
        .world()
        .host
        .answers
        .push_back(PayoutAnswer::BalanceTooLow);
    setup.service().settle(booking_id).await.unwrap();
    let row = setup.row(booking_id).await;
    assert_eq!(
        (row["status"].as_str(), row["waiting_for"].as_str()),
        (Some("waiting"), Some("shortfall"))
    );
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "sent");
    assert_eq!(setup.payouts().len(), 1);
}

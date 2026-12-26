use super::super::HostSees;
use super::fakes::Payouts;

#[tokio::test]
async fn a_refused_payout_is_sent_again_only_after_the_bank_details_change() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.sent().await;
    setup.base.world().host.move_payout(booking_id, "failed");
    setup.service().settle(booking_id).await.unwrap();
    let row = setup.row(booking_id).await;
    assert_eq!(row["status"], "failed");
    assert_eq!(row["failure_code"], "no_account");
    assert_eq!(row["failed_bank_id"], "ba_first");
    assert_eq!(setup.shown(booking_id).await, HostSees::FixBank);
    let told = setup.told("payout_setup_needed").await;
    assert_eq!(told.len(), 1);
    assert!(told[0].contains("Update your bank details"), "{told:?}");

    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.times_asked_to_pay(), 1, "the same bank is not tried");
    assert_eq!(setup.row(booking_id).await["waiting_for"], "bank");

    setup.base.world().host.bank_id = "ba_second";
    setup.forget_the_last_check(booking_id).await;
    assert!(setup.is_listed_as_due(booking_id).await);
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "sent");
    let payouts = setup.payouts();
    assert_eq!(payouts.len(), 2);
    assert_eq!(payouts[0].amount, payouts[1].amount);
    assert_eq!(payouts[1].bank_id, "ba_second");
    let keys = setup.keys_used();
    assert_ne!(keys[0], keys[1]);
}

#[tokio::test]
async fn a_payout_stripe_called_paid_can_still_fail_later() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.sent().await;
    setup.base.world().host.move_payout(booking_id, "paid");
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "paid");
    assert_eq!(setup.shown(booking_id).await, HostSees::Paid);

    setup.base.world().host.move_payout(booking_id, "failed");
    setup.forget_the_last_check(booking_id).await;
    assert!(setup.is_listed_as_due(booking_id).await);
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "failed");
    setup.base.world().host.bank_id = "ba_second";
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "sent");
    assert_eq!(setup.payouts().len(), 2);
}

#[tokio::test]
async fn a_missing_or_failing_bank_account_is_told_to_the_host_once() {
    for (bank_id, bank_status) in [("", "new"), ("ba_first", "errored")] {
        let Some(setup) = Payouts::start().await else {
            return;
        };
        let booking_id = setup.due().await;
        {
            let mut world = setup.base.world();
            world.host.bank_id = bank_id;
            world.host.bank_status = bank_status;
        }
        for _ in 0..3 {
            setup.service().settle(booking_id).await.unwrap();
        }
        assert_eq!(setup.shown(booking_id).await, HostSees::FixBank);
        assert_eq!(setup.told("payout_setup_needed").await.len(), 1);
        assert_eq!(setup.times_asked_to_pay(), 0);
    }
}

#[tokio::test]
async fn a_payout_stopped_by_hand_is_never_sent_again_by_itself() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.sent().await;
    setup.base.world().host.move_payout(booking_id, "canceled");
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "failed");
    setup.base.world().host.bank_id = "ba_second";
    setup.forget_the_last_check(booking_id).await;
    assert!(!setup.is_listed_as_due(booking_id).await);
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.times_asked_to_pay(), 1);
    assert_eq!(setup.shown(booking_id).await, HostSees::Checking);
    assert!(setup.told("payout_setup_needed").await.is_empty());
}

#[tokio::test]
async fn the_bank_details_button_opens_the_right_stripe_page() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let (host_id, guest_id) = (setup.base.host_id, setup.base.guest_id);
    let link = async |id| setup.service().bank_details_link(id).await.unwrap();
    assert_eq!(
        link(host_id).await.as_deref(),
        Some("https://connect.stripe.com/account_dashboard")
    );
    assert_eq!(link(guest_id).await, None);
    assert!(
        setup
            .service_with(true, false)
            .bank_details_link(host_id)
            .await
            .is_err()
    );
}

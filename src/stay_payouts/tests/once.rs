use axum::http::StatusCode;
use uuid::Uuid;

use super::fakes::Payouts;
use crate::guest_payments::tests::host_money::PayoutAnswer;

fn new_event() -> String {
    format!("evt_{}", Uuid::new_v4().simple())
}

#[tokio::test]
async fn jobs_running_at_the_same_moment_pay_once() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    let jobs: Vec<_> = (0..6)
        .map(|_| {
            let service = setup.service();
            tokio::spawn(async move { service.settle(booking_id).await })
        })
        .collect();
    for job in jobs {
        job.await.unwrap().unwrap();
    }
    assert_eq!(setup.payouts().len(), 1);
    assert_eq!(setup.times_asked_to_pay(), 1);
    assert_eq!(setup.told("payout_sent").await.len(), 1);
}

#[tokio::test]
async fn a_lost_answer_is_looked_up_and_never_paid_twice() {
    for (answer, asked) in [
        (PayoutAnswer::LostAfterItWasMade, 1),
        (PayoutAnswer::LostBeforeItWasMade, 2),
    ] {
        let Some(setup) = Payouts::start().await else {
            return;
        };
        let booking_id = setup.due().await;
        setup.base.world().host.answers.push_back(answer);
        setup.service().settle(booking_id).await.unwrap();
        assert_eq!(setup.status(booking_id).await, "sent", "{answer:?}");
        assert_eq!(setup.payouts().len(), 1, "{answer:?}");
        let mut keys = setup.keys_used();
        assert_eq!(keys.len(), asked, "{answer:?}");
        keys.dedup();
        assert_eq!(keys.len(), 1, "the key is reused: {answer:?}");
    }
}

#[tokio::test]
async fn a_restart_in_the_middle_of_a_payout_never_pays_twice() {
    for already_made in [true, false] {
        let Some(setup) = Payouts::start().await else {
            return;
        };
        let booking_id = setup.due().await;
        setup.stop_mid_call(booking_id).await;
        if already_made {
            let account = format!("acct_{}", setup.base.host_id.simple());
            let mut world = setup.base.world();
            world.host.add_payout(booking_id, &account, "pending");
        }
        assert!(setup.is_listed_as_due(booking_id).await);
        setup.service().settle(booking_id).await.unwrap();
        assert_eq!(setup.status(booking_id).await, "sent");
        assert_eq!(setup.payouts().len(), 1);
        assert_eq!(setup.times_asked_to_pay(), usize::from(!already_made));
    }
}

#[tokio::test]
async fn a_payout_is_found_after_stripe_forgets_the_key() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let (booking_id, other) = setup.due_and_earlier().await;
    setup.stop_mid_call(booking_id).await;
    {
        let account = format!("acct_{}", setup.base.host_id.simple());
        let mut world = setup.base.world();
        world.host.page_size = 1;
        world.host.add_payout(booking_id, &account, "pending");
        world.host.add_payout(other, &account, "pending");
        world.host.forget_keys();
    }
    setup
        .base
        .run(
            "UPDATE app.stay_payouts SET key_made_at = now() - interval '3 days' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "sent");
    assert_eq!(setup.times_asked_to_pay(), 0);
}

#[tokio::test]
async fn an_old_key_is_replaced_only_when_stripe_has_no_payout() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    setup.stop_mid_call(booking_id).await;
    let old_key = setup.row(booking_id).await["payout_key"].clone();
    setup
        .base
        .run(
            "UPDATE app.stay_payouts SET key_made_at = now() - interval '1 day' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    setup.service().settle(booking_id).await.unwrap();
    assert_ne!(setup.keys_used()[0], old_key.as_str().unwrap());
    assert_eq!(setup.payouts().len(), 1);
}

#[tokio::test]
async fn repeated_and_out_of_order_events_change_nothing_twice() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.sent().await;
    let payout_id = setup.payouts()[0].id.clone();
    let receiver = setup.receiver();
    setup.base.world().host.move_payout(booking_id, "paid");
    let paid = new_event();
    for (event, kind) in [
        (paid.clone(), "payout.paid"),
        (paid, "payout.paid"),
        (new_event(), "payout.created"),
        (new_event(), "payout.updated"),
    ] {
        let answer = setup.deliver(&receiver, &event, kind, &payout_id).await;
        assert_eq!(answer, StatusCode::OK, "{kind}");
        assert_eq!(setup.status(booking_id).await, "paid", "{kind}");
    }
    setup.base.world().host.move_payout(booking_id, "failed");
    for _ in 0..2 {
        setup
            .deliver(&receiver, &new_event(), "payout.failed", &payout_id)
            .await;
        assert_eq!(setup.status(booking_id).await, "failed");
    }
    setup.base.world().host.bank_id = "ba_second";
    setup.service().settle(booking_id).await.unwrap();
    let before = setup.settled_row(booking_id).await;
    let late = setup
        .deliver(&receiver, &new_event(), "payout.failed", &payout_id)
        .await;
    assert_eq!(late, StatusCode::OK);
    assert_eq!(setup.settled_row(booking_id).await, before);
    assert_eq!(setup.payouts().len(), 2);
}

#[tokio::test]
async fn two_payouts_or_a_wrong_amount_at_stripe_are_reported_and_nothing_is_sent() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    let account = format!("acct_{}", setup.base.host_id.simple());
    {
        let mut world = setup.base.world();
        world.host.add_payout(booking_id, &account, "pending");
        world.host.payouts[0].amount -= 1;
    }
    let wrong = setup.service().settle(booking_id).await.unwrap_err();
    assert!(wrong.to_string().contains("wrong amount"), "{wrong}");
    setup
        .base
        .world()
        .host
        .add_payout(booking_id, &account, "pending");
    let two = setup.service().settle(booking_id).await.unwrap_err();
    assert!(two.to_string().contains("2 payouts"), "{two}");
    assert_eq!(setup.times_asked_to_pay(), 0);
    assert_eq!(setup.status(booking_id).await, "waiting");
}

#[tokio::test]
async fn a_payout_owed_waits_while_the_switch_is_off() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    for stopped in [
        setup.service_with(false, true),
        setup.service_with(true, false),
    ] {
        stopped.check_payouts().await.unwrap();
        stopped.settle(booking_id).await.unwrap();
        assert_eq!(setup.status(booking_id).await, "waiting");
        assert_eq!(setup.times_asked_to_pay(), 0);
    }
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.payouts().len(), 1);
}

#[tokio::test]
async fn a_started_payout_that_becomes_held_goes_back_to_waiting() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    setup.stop_mid_call(booking_id).await;
    let off = setup.service_with(false, true);
    off.settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "sending");
    setup
        .base
        .run(
            "UPDATE app.stay_payouts SET sending_since = now() - interval '11 minutes' WHERE booking_id = $1",
            booking_id,
        )
        .await;
    off.settle(booking_id).await.unwrap();
    assert_eq!(setup.status(booking_id).await, "waiting");
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.payouts().len(), 1);
}

#[tokio::test]
async fn an_unreachable_stripe_leaves_the_payout_owed() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    setup.base.world().down = true;
    assert!(setup.service().settle(booking_id).await.is_err());
    assert_eq!(setup.status(booking_id).await, "waiting");
    setup.base.world().down = false;
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.payouts().len(), 1);
}

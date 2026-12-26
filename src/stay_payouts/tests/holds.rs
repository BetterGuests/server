use super::super::HostSees;
use super::fakes::Payouts;
use crate::db;

const REPORT: &str = "INSERT INTO app.stay_reports
    (booking_id, guest_id, host_id, listing_title, details, amount_cents, payment_intent_id, status)
    SELECT booking_id, guest_id, host_id, 'Paid House', 'No hot water', amount_cents, payment_intent_id, 'open'
    FROM app.guest_payments WHERE booking_id = $1";
const CLOSE_REPORT: &str = "UPDATE app.stay_reports
    SET status = 'resolved', resolved_by = host_id, resolved_at = now() WHERE booking_id = $1";
const REPORT_ABOUT_HOST: &str = "INSERT INTO app.user_reports
    (id, reporter_id, subject_id, target, listing_title, reporter_name, subject_name, reason, details)
    SELECT gen_random_uuid(), guest_id, host_id, 'host', 'Paid House', 'Guest', 'Host', 'unsafe', 'Not safe'
    FROM app.guest_payments WHERE booking_id = $1";
const CLOSE_REPORT_ABOUT_HOST: &str = "UPDATE app.user_reports
    SET status = 'dismissed', resolved_by = reporter_id, resolved_at = now()
    WHERE reporter_id = (SELECT guest_id FROM app.guest_payments WHERE booking_id = $1)";
const REFUND_DUE: &str =
    "UPDATE app.guest_payments SET full_refund_due_at = now() WHERE booking_id = $1";
const CANCELLED: &str = "UPDATE app.bookings SET status = 'cancelled' WHERE id = $1";
const DISPUTE: &str = "INSERT INTO app.payment_disputes
    (stripe_dispute_id, booking_id, status, amount_cents, last_event_at)
    SELECT 'dp_' || booking_id, booking_id, 'needs_response', amount_cents, now()
    FROM app.guest_payments WHERE booking_id = $1";
const DISPUTE_WON: &str = "UPDATE app.payment_disputes SET status = 'won' WHERE booking_id = $1";
const BAN: &str = "INSERT INTO app.account_bans (id, account_id, account_name, reason, banned_by)
    SELECT gen_random_uuid(), host_id, 'Member', 'A test ban', guest_id
    FROM app.guest_payments WHERE booking_id = $1";

#[tokio::test]
async fn an_open_report_pauses_the_payout_and_closing_it_lets_it_go() {
    for (open, close) in [
        (REPORT, CLOSE_REPORT),
        (REPORT_ABOUT_HOST, CLOSE_REPORT_ABOUT_HOST),
        (DISPUTE, DISPUTE_WON),
    ] {
        let Some(setup) = Payouts::start().await else {
            return;
        };
        let booking_id = setup.due().await;
        setup.base.run(open, booking_id).await;
        setup.service().settle(booking_id).await.unwrap();
        assert!(!setup.is_listed_as_due(booking_id).await, "{open}");
        assert!(setup.payouts().is_empty(), "{open}");
        assert_eq!(setup.shown(booking_id).await, HostSees::Paused, "{open}");
        let team_member = setup.base.make_team_member().await;
        let mut tx = db::user_tx(&setup.base.admin, team_member).await.unwrap();
        sqlx::query(close)
            .bind(booking_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert!(setup.is_listed_as_due(booking_id).await, "{close}");
        setup.service().settle(booking_id).await.unwrap();
        assert_eq!(setup.payouts().len(), 1, "{close}");
    }
}

#[tokio::test]
async fn a_refund_a_cancellation_or_a_ban_stops_the_payout() {
    for change in [REFUND_DUE, CANCELLED, BAN] {
        let Some(setup) = Payouts::start().await else {
            return;
        };
        let booking_id = setup.due().await;
        setup.base.run(change, booking_id).await;
        assert!(!setup.is_listed_as_due(booking_id).await, "{change}");
        setup.service().settle(booking_id).await.unwrap();
        assert!(setup.payouts().is_empty(), "{change}");
        assert_eq!(setup.status(booking_id).await, "waiting", "{change}");
    }
}

#[tokio::test]
async fn a_problem_landing_at_the_same_moment_still_stops_the_payout() {
    for change in [
        REPORT,
        REPORT_ABOUT_HOST,
        REFUND_DUE,
        CANCELLED,
        DISPUTE,
        BAN,
    ] {
        let Some(setup) = Payouts::start().await else {
            return;
        };
        let booking_id = setup.due().await;
        setup.change_during_the_payout(booking_id, change).await;
        assert!(setup.payouts().is_empty(), "{change}");
        assert_eq!(setup.times_asked_to_pay(), 0, "{change}");
        assert_eq!(setup.status(booking_id).await, "waiting", "{change}");
    }
}

#[tokio::test]
async fn a_dispute_or_refund_only_stripe_knows_about_stops_the_payout() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    for (disputed, refunded, reversed, reason) in [
        (true, 0, 0, "dispute"),
        (false, 1, 0, "refund"),
        (false, 0, 1, "refund"),
    ] {
        {
            let mut world = setup.base.world();
            world.host.disputed = disputed;
            world.host.refunded = refunded;
            world.host.reversed = reversed;
        }
        setup.service().settle(booking_id).await.unwrap();
        assert_eq!(setup.row(booking_id).await["waiting_for"], reason);
        assert_eq!(setup.times_asked_to_pay(), 0);
    }
}

#[tokio::test]
async fn a_stay_whose_payment_is_not_paid_owes_nothing() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.base.request(20).await;
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.stay_payouts WHERE booking_id = $1")
            .bind(booking_id)
            .fetch_one(&setup.base.admin)
            .await
            .unwrap();
    assert_eq!(rows, 0);
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.times_asked_to_pay(), 0);
    let hold: String = sqlx::query_scalar("SELECT app.stay_payout_hold($1)")
        .bind(booking_id)
        .fetch_one(&setup.base.pool)
        .await
        .unwrap();
    assert_eq!(hold, "payment");
}

use uuid::Uuid;

use super::super::HostSees;
use super::fakes::Payouts;
use crate::account_deletion::{PostgresAccountDeletionStore, Store as _};
use crate::guest_payments::tests::host_money::PayoutAnswer;
use crate::{db, testing};

const CHECKED_YESTERDAY: &str = "UPDATE app.host_stripe_accounts SET checked_at = now() - interval '25 hours' WHERE host_id = $1";

#[tokio::test]
async fn a_host_account_stripe_pauses_stops_payouts_and_tells_the_host() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    setup.base.run(CHECKED_YESTERDAY, setup.base.host_id).await;
    setup.base.world().host.account_active = false;
    setup.accounts().recheck_accounts().await.unwrap();
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.times_asked_to_pay(), 0);
    assert_eq!(setup.shown(booking_id).await, HostSees::FixAccount);
    let told = setup.told("payout_setup_needed").await;
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(told[0].starts_with("Stripe paused your payouts"));

    setup.base.world().host.account_active = true;
    setup.base.run(CHECKED_YESTERDAY, setup.base.host_id).await;
    setup.accounts().recheck_accounts().await.unwrap();
    setup.service().settle(booking_id).await.unwrap();
    assert_eq!(setup.payouts().len(), 1);
}

#[tokio::test]
async fn a_refusal_because_the_account_is_paused_is_noticed_at_once() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    setup
        .base
        .world()
        .host
        .answers
        .push_back(PayoutAnswer::AccountPaused);
    assert!(setup.service().settle(booking_id).await.is_err());
    assert_eq!(setup.status(booking_id).await, "waiting");
    assert_eq!(setup.shown(booking_id).await, HostSees::FixAccount);
    assert!(setup.payouts().is_empty());
}

#[tokio::test]
async fn a_host_can_delete_their_account_except_while_a_started_stay_is_not_paid_out() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let deletions = PostgresAccountDeletionStore::new(setup.base.pool.clone());
    let blocked = async || {
        !deletions
            .blockers(setup.base.host_id)
            .await
            .unwrap()
            .is_empty()
    };
    let booking_id = setup.base.paid(20).await;
    assert!(!blocked().await, "before check-in");
    setup
        .check_in_was(booking_id, "3 days", "America/Phoenix")
        .await;
    assert!(blocked().await, "past check-in and owed");
    setup.service().settle(booking_id).await.unwrap();
    assert!(blocked().await, "sent but not in the bank yet");
    setup.base.world().host.move_payout(booking_id, "paid");
    setup.service().settle(booking_id).await.unwrap();
    assert!(!blocked().await, "paid out");
}

#[tokio::test]
async fn only_the_host_sees_the_payout_and_nobody_can_write_it() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    let stranger = testing::signed_up_account(&setup.base.pool).await;
    for (account_id, seen) in [
        (setup.base.host_id, 1),
        (setup.base.guest_id, 0),
        (stranger, 0),
    ] {
        let service = setup.service();
        let one = service.payout_of(account_id, booking_id).await.unwrap();
        assert_eq!(usize::from(one.is_some()), seen);
        assert_eq!(service.payouts_of(account_id).await.unwrap().len(), seen);
        let mut tx = db::user_tx(&setup.base.pool, account_id).await.unwrap();
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM app.stay_payouts")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!(rows, i64::try_from(seen).unwrap());
        for write in [
            "UPDATE app.stay_payouts SET amount_cents = 1 WHERE booking_id = $1",
            "DELETE FROM app.stay_payouts WHERE booking_id = $1",
            "SELECT app.stay_payout_waits_for_refund($1)",
            "SELECT app.tell_host_about_payout($1, 'payout_sent', 'a', 'b')",
        ] {
            let mut tx = db::user_tx(&setup.base.pool, account_id).await.unwrap();
            let refused = sqlx::query(write)
                .bind(booking_id)
                .execute(&mut *tx)
                .await
                .expect_err(write);
            assert_eq!(
                db::error_code(&refused).as_deref(),
                Some("42501"),
                "{write}"
            );
        }
    }
}

#[tokio::test]
async fn a_payout_change_that_matches_no_row_raises_an_error() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    for call in [
        "SELECT app.begin_stay_payout($1, $2, 'ba_first')",
        "SELECT app.keep_stay_payout_waiting($1, $2, 'clearing', false)",
        "SELECT app.record_stay_payout_sent($1, $2, 'po_wrong')",
        "SELECT app.record_stay_payout_paid($1, $2)",
        "SELECT app.record_stay_payout_failed($1, $2, 'po_wrong', 'ba_first', 'no_account')",
        "SELECT app.free_stay_payout($1, $2, '')",
    ] {
        let error = sqlx::query(call)
            .bind(booking_id)
            .bind(Uuid::new_v4())
            .execute(&setup.base.pool)
            .await
            .expect_err(call);
        assert_eq!(db::error_code(&error).as_deref(), Some("BG002"), "{call}");
    }
    assert_eq!(setup.status(booking_id).await, "waiting");
}

#[tokio::test]
async fn undoing_the_payout_migration_refuses_to_destroy_payout_records() {
    let Some(setup) = Payouts::start().await else {
        return;
    };
    let booking_id = setup.due().await;
    let migrator = testing::migration_pool().await.expect("migration database");
    let migration = include_str!("../../../db/migrations/00131_stay_payouts.sql");
    let (_, down) = migration.split_once("-- +goose Down").expect("a way back");
    let (before, statement) = down
        .split_once("-- +goose StatementBegin")
        .expect("one statement");
    let (statement, after) = statement
        .split_once("-- +goose StatementEnd")
        .expect("the end of the statement");
    assert_eq!((before.trim(), after.trim()), ("", ""));
    let refused = sqlx::raw_sql(sqlx::AssertSqlSafe(statement.to_owned()))
        .execute(&migrator)
        .await
        .expect_err("live records must stop the undo")
        .to_string();
    assert!(
        refused.contains("hosts are owed or were sent payouts"),
        "{refused}"
    );
    assert_eq!(setup.status(booking_id).await, "waiting");
}

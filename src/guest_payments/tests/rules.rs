use chrono::Utc;
use uuid::Uuid;

use super::fakes::Setup;
use crate::account_deletion::{PostgresAccountDeletionStore, Store as _};
use crate::db;
use crate::stays::{PostgresStayStore, StayStore as _};
use crate::testing;

#[tokio::test]
async fn a_payment_is_read_only_by_its_guest_and_host_and_written_by_nobody() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    let stranger = testing::signed_up_account(&setup.pool).await;
    for (account_id, seen) in [(setup.guest_id, 1), (setup.host_id, 1), (stranger, 0)] {
        let mut tx = db::user_tx(&setup.pool, account_id).await.unwrap();
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM app.guest_payments WHERE booking_id = $1")
                .bind(booking_id)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
        assert_eq!(rows, seen);
        for write in [
            "UPDATE app.guest_payments SET status = 'paid', paid_at = now() WHERE booking_id = $1",
            "DELETE FROM app.guest_payments WHERE booking_id = $1",
            "UPDATE app.bookings SET pays_here = false WHERE id = $1",
            "UPDATE app.bookings SET requested_at = now() WHERE id = $1",
        ] {
            let mut tx = db::user_tx(&setup.pool, account_id).await.unwrap();
            let written = sqlx::query(write).bind(booking_id).execute(&mut *tx).await;
            assert!(written.is_err(), "{write}");
        }
    }
    let secured: bool = sqlx::query_scalar(
        "SELECT relrowsecurity AND relforcerowsecurity FROM pg_class WHERE oid = 'app.guest_payments'::regclass",
    )
    .fetch_one(&setup.admin)
    .await
    .unwrap();
    assert!(secured);
}

#[tokio::test]
async fn the_guest_cannot_skip_paying_through_the_database() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.start_paying(20).await.id;
    for status in ["requested", "confirmed", "cancelled"] {
        for account_id in [setup.guest_id, setup.host_id] {
            let mut tx = db::user_tx(&setup.pool, account_id).await.unwrap();
            let changed = sqlx::query("UPDATE app.bookings SET status = $2 WHERE id = $1")
                .bind(booking_id)
                .bind(status)
                .execute(&mut *tx)
                .await;
            assert!(
                changed.map_or(true, |done| done.rows_affected() == 0),
                "{status}"
            );
        }
    }
}

#[tokio::test]
async fn a_change_that_matches_no_row_raises_an_error() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    for call in [
        "SELECT app.save_guest_checkout($1, $2, 'cs_wrong')",
        "SELECT app.record_guest_hold($1, $2, 'pi_wrong', '')",
        "SELECT app.begin_guest_capture($1, $2)",
        "SELECT app.record_guest_charge($1, $2, 'ch_wrong', '', now())",
        "SELECT app.begin_guest_release($1, $2)",
        "SELECT app.finish_guest_release($1, $2)",
        "SELECT app.fail_guest_payment($1, $2, true)",
        "SELECT app.free_guest_payment($1, $2, '')",
    ] {
        let error = sqlx::query(call)
            .bind(booking_id)
            .bind(Uuid::new_v4())
            .execute(&setup.pool)
            .await
            .expect_err(call);
        assert_eq!(db::error_code(&error).as_deref(), Some("BG002"), "{call}");
    }
    assert_eq!(setup.statuses(booking_id).await, ("requested", "held"));
}

#[tokio::test]
async fn an_open_payment_blocks_the_guest_from_deleting_their_account() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let deletions = PostgresAccountDeletionStore::new(setup.pool.clone());
    let blocked = async |account_id: Uuid| -> Vec<String> {
        deletions
            .blockers(account_id)
            .await
            .unwrap()
            .into_iter()
            .map(|blocker| blocker.reason)
            .collect()
    };
    let booking_id = setup.request(20).await;
    assert_eq!(blocked(setup.guest_id).await, ["payment_open"]);
    assert!(deletions.delete_data(setup.guest_id, &[]).await.is_err());
    assert!(blocked(setup.host_id).await.is_empty());
    setup
        .bookings()
        .approve(setup.host_id, booking_id)
        .await
        .unwrap();
    for account_id in [setup.guest_id, setup.host_id] {
        assert!(blocked(account_id).await.is_empty());
    }
    assert_eq!(
        deletions.hosted_stays_ahead(setup.host_id).await.unwrap(),
        [booking_id]
    );
}

#[tokio::test]
async fn a_booking_hidden_from_the_host_is_hidden_from_the_deletion_check() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let deletions = PostgresAccountDeletionStore::new(setup.pool.clone());
    let booking_id = setup.start_paying(20).await.id;
    assert_eq!(
        deletions.blockers(setup.guest_id).await.unwrap().len(),
        1,
        "the guest is still paying"
    );
    setup
        .run(
            "UPDATE app.bookings SET starts_on = current_date - 3, ends_on = current_date - 1 WHERE id = $1",
            booking_id,
        )
        .await;
    assert!(deletions.blockers(setup.host_id).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_unpaid_stay_cannot_be_checked_into_in_the_database() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let stays = PostgresStayStore::new(setup.pool.clone());
    let checked_in = async |booking_id: Uuid| -> bool {
        stays
            .check_in(setup.guest_id, booking_id, Utc::now())
            .await
            .unwrap();
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM app.booking_stays WHERE booking_id = $1)")
            .bind(booking_id)
            .fetch_one(&setup.admin)
            .await
            .unwrap()
    };
    let unpaid = setup.request(20).await;
    setup
        .run(
            "UPDATE app.bookings SET status = 'confirmed' WHERE id = $1",
            unpaid,
        )
        .await;
    assert!(!checked_in(unpaid).await);
    let paid = setup.paid(40).await;
    assert!(checked_in(paid).await);
}

#[tokio::test]
async fn undoing_the_migrations_refuses_to_destroy_live_payment_records() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let booking_id = setup.request(20).await;
    let migrator = testing::migration_pool().await.expect("migration database");
    for (migration, refusal) in [
        (
            include_str!("../../../db/migrations/00129_guest_payments.sql"),
            "guest payments are still live",
        ),
        (
            include_str!("../../../db/migrations/00128_host_stripe_accounts.sql"),
            "hosts have Stripe accounts",
        ),
    ] {
        let (_, down) = migration.split_once("-- +goose Down").expect("a way back");
        let down = down
            .replace("__APP_ROLE__", "betterguests_app")
            .replace("__MIGRATOR_ROLE__", "betterguests_migrator");
        let (before, statement) = down
            .split_once("-- +goose StatementBegin")
            .expect("one statement");
        let (statement, after) = statement
            .split_once("-- +goose StatementEnd")
            .expect("the end of the statement");
        assert_eq!(
            (before.trim(), after.trim()),
            ("", ""),
            "the whole undo is one statement, so it happens fully or not at all"
        );
        assert!(statement.trim().starts_with("DO $undo$"));
        assert!(statement.trim().ends_with("$undo$;"));
        let refused = sqlx::raw_sql(sqlx::AssertSqlSafe(statement.to_owned()))
            .execute(&migrator)
            .await
            .expect_err("live records must stop the undo")
            .to_string();
        assert!(refused.contains(refusal), "{refused}");
    }
    assert_eq!(setup.statuses(booking_id).await, ("requested", "held"));
}

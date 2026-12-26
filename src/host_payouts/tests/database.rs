use chrono::TimeDelta;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::events::Refusal;
use super::super::*;
use super::fakes::*;
use crate::{db, testing};

fn shown(status: SignUp, stripe_is_checking: bool) -> Status {
    Status {
        status,
        stripe_is_checking,
        guest_payments_on: true,
    }
}

async fn event_is_done(admin: &PgPool, event_id: &str) -> bool {
    sqlx::query_scalar("SELECT handled_at IS NOT NULL FROM app.stripe_events WHERE event_id = $1")
        .bind(event_id)
        .fetch_one(admin)
        .await
        .unwrap()
}

fn new_event_id() -> String {
    format!("evt_{}", Uuid::new_v4().simple())
}

#[tokio::test]
async fn a_host_goes_from_not_started_to_ready_and_a_repeat_event_changes_nothing() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let service = setup.service();
    let receiver = setup.receiver();
    let status = async || service.status(setup.host_id).await.unwrap();

    assert_eq!(status().await, shown(SignUp::NotStarted, false));
    assert!(setup.stripe.received().is_empty());

    assert_eq!(service.sign_up(setup.host_id).await.unwrap(), LINK);
    assert_eq!(status().await, shown(SignUp::NeedsDetails, false));
    assert_eq!(setup.row().await["manual_payouts_set"], json!(true));

    let account_id = setup.account_id().await;
    setup.world().transfers = "pending";
    setup.world().payouts = "pending";
    setup.world().requirements = json!([]);
    deliver(&receiver, &account_event(&new_event_id(), &account_id))
        .await
        .unwrap();
    assert_eq!(status().await, shown(SignUp::NeedsDetails, true));

    setup.world().finish_sign_up();
    let event_id = new_event_id();
    let event = account_event(&event_id, &account_id);
    deliver(&receiver, &event).await.unwrap();
    assert_eq!(status().await, shown(SignUp::Ready, false));
    assert!(event_is_done(&setup.admin, &event_id).await);

    let (row, calls) = (setup.row().await, setup.stripe.received().len());
    setup.world().transfers = "restricted";
    deliver(&receiver, &event).await.unwrap();
    assert_eq!(setup.row().await, row);
    assert_eq!(setup.stripe.received().len(), calls);
}

#[tokio::test]
async fn quick_clicks_make_one_stripe_account() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let clicks: Vec<_> = (0..6)
        .map(|_| {
            let (service, host_id) = (setup.service(), setup.host_id);
            tokio::spawn(async move { service.sign_up(host_id).await })
        })
        .collect();
    for click in clicks {
        assert_eq!(click.await.unwrap().unwrap(), LINK);
    }
    assert_eq!(setup.calls("POST", "/v2/core/accounts").len(), 1);
    assert_eq!(setup.calls("POST", "/v2/core/account_links").len(), 6);
}

#[tokio::test]
async fn a_lost_reply_is_retried_with_the_same_key() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.world().lose_next_creation = true;
    let service = setup.service();
    assert!(service.sign_up(setup.host_id).await.is_err());
    assert_eq!(
        service.status(setup.host_id).await.unwrap().status,
        SignUp::NotStarted
    );
    service.sign_up(setup.host_id).await.unwrap();
    let created = setup.calls("POST", "/v2/core/accounts");
    assert_eq!(created.len(), 2);
    assert_eq!(
        created[0].header("idempotency-key"),
        created[1].header("idempotency-key")
    );
    assert_eq!(setup.world().accounts.len(), 1);
}

#[tokio::test]
async fn a_key_stripe_ties_to_other_details_is_replaced() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.world().refuse_next_key = true;
    let service = setup.service();
    assert!(service.sign_up(setup.host_id).await.is_err());
    service.sign_up(setup.host_id).await.unwrap();
    let created = setup.calls("POST", "/v2/core/accounts");
    assert_ne!(
        created[0].header("idempotency-key"),
        created[1].header("idempotency-key")
    );
}

#[tokio::test]
async fn sign_up_is_refused_while_off_or_without_an_email() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let off = setup.service_with(guest_payments_for(&[]), Some("host@example.com"));
    assert!(matches!(off.sign_up(setup.host_id).await, Err(Error::Off)));
    assert_eq!(
        off.status(setup.host_id).await.unwrap(),
        Status {
            status: SignUp::NotStarted,
            stripe_is_checking: false,
            guest_payments_on: false,
        }
    );
    let no_email = setup.service_with(guest_payments_for(&[setup.host_id]), None);
    assert!(matches!(
        no_email.sign_up(setup.host_id).await,
        Err(Error::EmailNeeded)
    ));
    assert!(setup.stripe.received().is_empty());
    assert_eq!(setup.service().sign_up(setup.host_id).await.unwrap(), LINK);
}

#[tokio::test]
async fn a_failed_event_is_left_open_for_the_next_delivery() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.service().sign_up(setup.host_id).await.unwrap();
    let receiver = setup.receiver();
    let event_id = new_event_id();
    let event = account_event(&event_id, &setup.account_id().await);

    setup.world().finish_sign_up();
    setup.world().reads_fail = true;
    assert!(matches!(
        deliver(&receiver, &event).await,
        Err(Refusal::NotHandled { .. })
    ));
    assert!(!event_is_done(&setup.admin, &event_id).await);

    setup.world().reads_fail = false;
    deliver(&receiver, &event).await.unwrap();
    assert!(event_is_done(&setup.admin, &event_id).await);
    assert_eq!(
        setup.service().status(setup.host_id).await.unwrap().status,
        SignUp::Ready
    );
}

#[tokio::test]
async fn a_host_is_not_ready_until_payouts_are_manual_and_the_recheck_repairs_it() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.world().interval_can_change = false;
    setup.world().finish_sign_up();
    let service = setup.service();
    assert_eq!(service.sign_up(setup.host_id).await.unwrap(), LINK);
    assert_eq!(
        service.status(setup.host_id).await.unwrap(),
        shown(SignUp::NeedsDetails, true)
    );

    setup.world().interval_can_change = true;
    let before = setup.row().await;
    service.recheck_accounts().await.unwrap();
    assert_eq!(setup.row().await, before);

    setup.make_last_check_old().await;
    assert!(service.recheck_accounts().await.unwrap() >= 1);
    assert_eq!(setup.row().await["ready"], json!(true));

    let checked = setup.row().await;
    service.recheck_accounts().await.unwrap();
    assert_eq!(setup.row().await, checked);
}

#[tokio::test]
async fn a_ready_host_is_checked_again_every_day() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.world().finish_sign_up();
    let service = setup.service();
    service.sign_up(setup.host_id).await.unwrap();
    assert_eq!(setup.row().await["ready"], json!(true));
    setup.world().transfers = "restricted";
    service.recheck_accounts().await.unwrap();
    assert_eq!(setup.row().await["ready"], json!(true));
    sqlx::query(
        "UPDATE app.host_stripe_accounts SET checked_at = now() - interval '25 hours' WHERE host_id = $1",
    )
    .bind(setup.host_id)
    .execute(&setup.admin)
    .await
    .unwrap();
    service.recheck_accounts().await.unwrap();
    assert_eq!(setup.row().await["ready"], json!(false));
}

#[tokio::test]
async fn coming_back_from_stripe_reads_the_state_without_an_event() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let service = setup.service();
    service.sign_up(setup.host_id).await.unwrap();
    setup.world().finish_sign_up();
    assert_eq!(
        service.status(setup.host_id).await.unwrap().status,
        SignUp::NeedsDetails
    );
    setup.make_last_check_old().await;
    setup.world().reads_fail = true;
    assert_eq!(
        service.status(setup.host_id).await.unwrap().status,
        SignUp::NeedsDetails
    );
    setup.world().reads_fail = false;
    assert_eq!(
        service.status(setup.host_id).await.unwrap().status,
        SignUp::Ready
    );
}

#[tokio::test]
async fn an_older_read_never_replaces_a_newer_one() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.service().sign_up(setup.host_id).await.unwrap();
    let account_id = setup.account_id().await;
    let read_at = setup.store.read_time(&account_id).await.unwrap().unwrap();
    let state = |status: &str| AccountState {
        transfers_status: status.to_owned(),
        payouts_status: status.to_owned(),
        details_needed: false,
    };
    setup
        .store
        .record(&account_id, &state("active"), Some(true), read_at)
        .await
        .unwrap();
    let newest = setup.row().await;
    setup
        .store
        .record(
            &account_id,
            &state("restricted"),
            Some(false),
            read_at - TimeDelta::seconds(1),
        )
        .await
        .unwrap();
    assert_eq!(setup.row().await, newest);
}

async fn rows_seen_by(pool: &PgPool, reader: Uuid) -> i64 {
    let mut tx = db::user_tx(pool, reader).await.unwrap();
    sqlx::query_scalar("SELECT count(*) FROM app.host_stripe_accounts")
        .fetch_one(&mut *tx)
        .await
        .unwrap()
}

#[tokio::test]
async fn one_host_cannot_see_or_change_another_hosts_account() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.service().sign_up(setup.host_id).await.unwrap();
    let other = testing::signed_up_account(&setup.pool).await;
    assert_eq!(rows_seen_by(&setup.pool, setup.host_id).await, 1);
    assert_eq!(rows_seen_by(&setup.pool, other).await, 0);
    assert!(setup.store.account(other).await.unwrap().is_none());

    for attack in [
        "UPDATE app.host_stripe_accounts SET manual_payouts_set = true",
        "INSERT INTO app.host_stripe_accounts (host_id) VALUES (app.current_user_id())",
        "DELETE FROM app.host_stripe_accounts",
        "SELECT event_id FROM app.stripe_events",
    ] {
        let mut tx = db::user_tx(&setup.pool, setup.host_id).await.unwrap();
        let refused = sqlx::query(attack).execute(&mut *tx).await.unwrap_err();
        assert_eq!(
            db::error_code(&refused).as_deref(),
            Some("42501"),
            "{attack}"
        );
    }
}

fn is_missing_row(outcome: Result<(), Error>) -> bool {
    match outcome {
        Err(Error::Database { source, .. }) => db::error_code(&source).as_deref() == Some("P0002"),
        _ => false,
    }
}

#[tokio::test]
async fn a_change_that_touches_no_row_is_an_error() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let (store, host_id) = (&setup.store, setup.host_id);
    let state = AccountState {
        transfers_status: "active".to_owned(),
        payouts_status: "active".to_owned(),
        details_needed: false,
    };
    assert!(is_missing_row(store.save_account(host_id, "acct_x").await));
    assert!(is_missing_row(store.release(host_id, false).await));
    assert!(is_missing_row(
        store
            .record("acct_nobody", &state, None, chrono::Utc::now())
            .await
    ));
    assert!(is_missing_row(store.finish_event("evt_never_saved").await));

    setup.service().sign_up(host_id).await.unwrap();
    assert!(is_missing_row(
        store.save_account(host_id, "acct_someone_else").await
    ));
    assert_ne!(
        setup.row().await["account_id"],
        Value::from("acct_someone_else")
    );
}

#[tokio::test]
async fn events_about_other_things_are_saved_and_done() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    let receiver = setup.receiver();
    for (kind, body) in [
        (
            "a stranger's account",
            account_event(&new_event_id(), "acct_stranger"),
        ),
        (
            "a payment",
            json!({
                "id": new_event_id(),
                "type": "payment_intent.succeeded",
                "livemode": false,
                "data": { "object": { "id": "pi_1", "object": "payment_intent" } }
            })
            .to_string(),
        ),
        (
            "no subject at all",
            json!({ "id": new_event_id(), "type": "balance.available", "data": { "object": {} } })
                .to_string(),
        ),
    ] {
        deliver(&receiver, &body).await.expect(kind);
        let event: Value = serde_json::from_str(&body).unwrap();
        assert!(
            event_is_done(&setup.admin, event["id"].as_str().unwrap()).await,
            "{kind}"
        );
    }
    assert!(setup.stripe.received().is_empty());
}

#[tokio::test]
async fn a_closed_account_stops_being_ready() {
    let Some(setup) = Setup::start().await else {
        return;
    };
    setup.world().finish_sign_up();
    setup.service().sign_up(setup.host_id).await.unwrap();
    assert_eq!(setup.row().await["ready"], json!(true));
    setup.world().closed = true;
    let snapshot = json!({
        "id": new_event_id(),
        "type": "account.updated",
        "livemode": false,
        "data": { "object": { "id": setup.account_id().await, "object": "account" } }
    });
    deliver(&setup.receiver(), &snapshot.to_string())
        .await
        .unwrap();
    assert_eq!(setup.row().await["ready"], json!(false));
}

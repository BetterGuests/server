use serde_json::{Value, json};
use uuid::Uuid;

use super::super::*;
use super::fakes::client_of;
use crate::stripe_api::fake_stripe::{FakeStripe, reply};

const VERSION: &str = "2026-12-16.endive";

fn capabilities(transfers: &str, payouts: &str) -> Value {
    json!({ "recipient": { "capabilities": { "stripe_balance": {
        "stripe_transfers": { "status": transfers },
        "payouts": { "status": payouts }
    } } } })
}

#[tokio::test]
async fn an_account_is_created_for_a_us_host_who_only_receives_money() {
    let stripe = FakeStripe::start(|_, _| reply(200, r#"{"id":"acct_1"}"#)).await;
    let gateway = StripeGateway::new(&client_of(&stripe));
    let (host_id, key) = (Uuid::new_v4(), Uuid::new_v4());
    let account_id = gateway
        .create_account(host_id, "host@example.com", key)
        .await
        .unwrap();
    assert_eq!(account_id, "acct_1");
    let request = &stripe.received()[0];
    assert_eq!(request.target, "/v2/core/accounts");
    assert_eq!(request.header("stripe-version"), VERSION);
    assert_eq!(
        request.header("idempotency-key"),
        format!("host-payout-account-{key}")
    );
    let body: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(body["identity"]["country"], "us");
    assert_eq!(body["defaults"]["currency"], "usd");
    assert_eq!(body["dashboard"], "express");
    assert_eq!(body["contact_email"], "host@example.com");
    assert_eq!(body["metadata"]["host_id"], host_id.to_string());
    assert_eq!(
        body["configuration"],
        json!({ "recipient": { "capabilities": {
            "stripe_balance": { "stripe_transfers": { "requested": true } }
        } } })
    );
    assert_eq!(
        body["defaults"]["responsibilities"],
        json!({ "fees_collector": "application", "losses_collector": "application" })
    );
}

#[tokio::test]
async fn the_link_asks_for_everything_and_comes_back_to_the_page() {
    let stripe = FakeStripe::start(|_, _| reply(200, r#"{"url":"https://x.stripe.com/1"}"#)).await;
    let page = "https://app.example.com/hosting/payments";
    let url = StripeGateway::new(&client_of(&stripe))
        .sign_up_link("acct_1", page)
        .await
        .unwrap();
    assert_eq!(url, "https://x.stripe.com/1");
    let request = &stripe.received()[0];
    assert_eq!(request.target, "/v2/core/account_links");
    assert_eq!(
        serde_json::from_str::<Value>(&request.body).unwrap(),
        json!({
            "account": "acct_1",
            "use_case": {
                "type": "account_onboarding",
                "account_onboarding": {
                    "collection_options": { "fields": "eventually_due" },
                    "return_url": page,
                    "refresh_url": page
                }
            }
        })
    );
}

async fn state_from(account: Value) -> Result<AccountState, Error> {
    let stripe = FakeStripe::start(move |_, _| reply(200, account.to_string())).await;
    let state = StripeGateway::new(&client_of(&stripe))
        .account_state("acct_1")
        .await;
    assert_eq!(
        stripe.received()[0].target,
        "/v2/core/accounts/acct_1?include[0]=configuration.recipient&include[1]=requirements"
    );
    state
}

#[tokio::test]
async fn only_what_the_host_must_do_now_counts_as_details_needed() {
    let entry = |from: &str, status: &str| json!({ "awaiting_action_from": from, "minimum_deadline": { "status": status } });
    for (name, entries, wanted) in [
        ("nothing", json!([]), false),
        ("no list", Value::Null, false),
        ("due now", json!([entry("user", "currently_due")]), true),
        ("overdue", json!([entry("user", "past_due")]), true),
        ("later", json!([entry("user", "eventually_due")]), false),
        ("with Stripe", json!([entry("stripe", "past_due")]), false),
        ("unclear", json!([{}]), true),
        (
            "one of two",
            json!([entry("stripe", "past_due"), entry("user", "past_due")]),
            true,
        ),
    ] {
        let state = state_from(json!({
            "id": "acct_1",
            "configuration": capabilities("active", "pending"),
            "requirements": { "entries": entries }
        }))
        .await
        .unwrap();
        assert_eq!(
            state,
            AccountState {
                transfers_status: "active".to_owned(),
                payouts_status: "pending".to_owned(),
                details_needed: wanted,
            },
            "{name}"
        );
    }
}

#[tokio::test]
async fn a_closed_or_bare_account_is_never_active() {
    let closed = state_from(json!({
        "id": "acct_1",
        "closed": true,
        "configuration": capabilities("active", "active")
    }))
    .await
    .unwrap();
    assert_eq!(closed.transfers_status, "closed");
    let bare = state_from(json!({ "id": "acct_1" })).await.unwrap();
    assert_eq!(
        (bare.transfers_status, bare.payouts_status),
        Default::default()
    );
    assert!(state_from(json!({ "id": "acct_2" })).await.is_err());
    assert!(state_from(json!({})).await.is_err());
}

fn interval(value: &str) -> String {
    json!({ "payments": { "payouts": { "schedule": { "interval": value } } } }).to_string()
}

#[tokio::test]
async fn payouts_are_made_manual_once_and_only_believed_when_stripe_says_so() {
    for (before, after, wanted, calls) in [
        ("manual", "manual", true, 1),
        ("daily", "manual", true, 2),
        ("daily", "daily", false, 2),
    ] {
        let stripe = FakeStripe::start(move |_, index| {
            reply(200, interval(if index == 0 { before } else { after }))
        })
        .await;
        let outcome = StripeGateway::new(&client_of(&stripe))
            .ensure_manual_payouts("acct_1")
            .await;
        assert_eq!(outcome.is_ok(), wanted, "{before} to {after}");
        let received = stripe.received();
        assert_eq!(received.len(), calls);
        for request in &received {
            assert_eq!(request.target, "/v1/balance_settings");
            assert_eq!(request.header("stripe-account"), "acct_1");
            assert_eq!(request.header("stripe-version"), VERSION);
        }
        if let Some(change) = received.get(1) {
            assert_eq!(change.body, "payments[payouts][schedule][interval]=manual");
        }
    }
}

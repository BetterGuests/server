use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::{get, post};
use chrono::{TimeDelta, TimeZone, Utc};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::service::next_end;
use super::super::*;
use super::fakes::*;
use crate::web::CurrentUser;

#[tokio::test]
async fn purchase_charges_the_tier_price_for_thirty_days() {
    let test = ready();
    let boost = test.purchase("featured", true).await.unwrap();
    assert_eq!(test.charger.state().amounts, [4995]);
    assert_eq!(
        test.charger.state().references,
        [format!("boost-{}", boost.id)]
    );
    assert_eq!((boost.ends_at - boost.starts_at).to_std(), Ok(PERIOD));
    assert_eq!(boost.tier_level, 2);
    assert!(boost.auto_renew);
}

#[tokio::test]
async fn purchase_refuses_unknown_tier() {
    let test = ready();
    let outcome = test.purchase("gold", true).await;
    assert!(matches!(outcome, Err(Error::UnknownTier)));
    assert!(test.charger.state().amounts.is_empty());
}

#[tokio::test]
async fn purchase_refuses_another_hosts_listing() {
    let test = ready();
    test.store.state().state.host_id = Uuid::new_v4();
    let outcome = test
        .service
        .purchase(Uuid::new_v4(), test.listing_id, "spotlight", false)
        .await;
    assert!(matches!(outcome, Err(Error::NotOwner)));
    assert!(test.charger.state().amounts.is_empty());
}

#[tokio::test]
async fn purchase_refuses_unpublished_listing() {
    let test = ready();
    test.store.state().state.published = false;
    let outcome = test.purchase("spotlight", false).await;
    assert!(matches!(outcome, Err(Error::NotPublished)));
}

#[tokio::test]
async fn purchase_needs_a_card_and_no_failed_payment() {
    let test = ready();
    test.charger.state().has_card = false;
    let outcome = test.purchase("spotlight", false).await;
    assert!(matches!(outcome, Err(Error::NoCard)));
    {
        let mut charger = test.charger.state();
        charger.has_card = true;
        charger.held = true;
    }
    let outcome = test.purchase("spotlight", false).await;
    assert!(matches!(outcome, Err(Error::OnHold)));
}

#[tokio::test]
async fn purchase_twice_for_one_listing_charges_once() {
    let test = ready();
    test.purchase("spotlight", false).await.unwrap();
    let outcome = test.purchase("premier", false).await;
    assert!(matches!(outcome, Err(Error::AlreadyBoosted)));
    assert_eq!(test.charger.state().amounts.len(), 1);
}

#[tokio::test]
async fn purchase_refunds_when_the_boost_cannot_be_saved() {
    let test = ready();
    test.store.state().refuse_create = true;
    let outcome = test.purchase("spotlight", false).await;
    assert!(matches!(outcome, Err(Error::AlreadyBoosted)));
    assert_eq!(test.charger.state().refunded.len(), 1);
}

#[tokio::test]
async fn failed_charge_leaves_no_boost() {
    let test = ready();
    test.charger.state().fails = Some(ChargeFails::Declined);
    let error = test.purchase("spotlight", false).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "charge boost: the card needs another step before it can be charged"
    );
    assert!(test.store.state().boosts.is_empty());
}

fn expire(test: &Fixture, mut boost: Boost) {
    boost.ends_at = Utc::now() - TimeDelta::minutes(1);
    test.store.state().boosts.insert(boost.id, boost);
}

#[tokio::test]
async fn renew_charges_again_and_extends_an_auto_renewing_boost() {
    let test = ready();
    let boost = test.purchase("spotlight", true).await.unwrap();
    let id = boost.id;
    expire(&test, boost);
    test.service.renew().await.unwrap();
    let renewed = test.store.boost(id);
    assert_eq!(renewed.status, STATUS_ACTIVE);
    assert_eq!(renewed.periods_paid, 2);
    assert!(renewed.ends_at > Utc::now());
    assert_eq!(test.charger.state().amounts.len(), 2);
    assert_eq!(test.charger.state().references[1], format!("boost-{id}-2"));
}

#[tokio::test]
async fn renew_ends_a_boost_that_stopped_renewing() {
    let test = ready();
    let boost = test.purchase("spotlight", false).await.unwrap();
    let id = boost.id;
    expire(&test, boost);
    test.service.renew().await.unwrap();
    assert_eq!(test.store.boost(id).status, STATUS_ENDED);
    assert_eq!(test.charger.state().amounts.len(), 1);
}

#[tokio::test]
async fn renew_ends_a_boost_when_the_card_fails() {
    let test = ready();
    let boost = test.purchase("spotlight", true).await.unwrap();
    let id = boost.id;
    expire(&test, boost);
    test.charger.state().fails = Some(ChargeFails::Declined);
    test.service.renew().await.unwrap();
    assert_eq!(test.store.boost(id).status, STATUS_ENDED);
}

#[test]
fn next_end_starts_from_now_when_the_job_was_late() {
    let now = Utc.with_ymd_and_hms(2026, 12, 20, 0, 0, 0).unwrap();
    let late = now - TimeDelta::days(5);
    assert_eq!(next_end(late, now), now + PERIOD);
    let early = now + TimeDelta::hours(1);
    assert_eq!(next_end(early, now), early + PERIOD);
}

#[test]
fn higher_tiers_reach_more_pages() {
    let reach: Vec<(&str, usize)> = tiers()
        .iter()
        .map(|tier| (tier.key, tier.placements.len()))
        .collect();
    assert_eq!(reach, [("spotlight", 2), ("featured", 3), ("premier", 4)]);
}

#[tokio::test]
async fn an_overview_lists_an_empty_array_when_nothing_is_boosted() {
    let test = ready();
    let overview = test.service.overview(test.host_id).await.unwrap();
    let json = serde_json::to_value(&overview).unwrap();
    assert_eq!(json["boosts"], serde_json::json!([]));
    assert_eq!(
        json["tiers"][0],
        serde_json::json!({
            "level": 1, "key": "spotlight", "name": "Spotlight",
            "price_cents": 2495, "placements": ["search", "map"]
        })
    );
}

#[tokio::test]
async fn boost_routes_answer_like_the_previous_server() {
    let test = ready();
    let router = Router::new()
        .route("/boosts", get(overview))
        .route(
            "/listings/{listing_id}/boost",
            post(purchase).delete(stop_renewing).put(resume_renewing),
        )
        .with_state(Arc::new(test.service.clone()));
    let path = format!("/listings/{}/boost", test.listing_id);
    let call = async |method: &str, path: &str, body: &str| {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .body(Body::from(body.to_owned()))
            .unwrap();
        request.extensions_mut().insert(CurrentUser(test.host_id));
        let response = router.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        (status, body)
    };
    let error = |status: u16, message: &str| (status, serde_json::json!({ "error": message }));

    assert_eq!(
        call("POST", "/listings/nope/boost", "{}").await,
        error(404, "listing not found")
    );
    assert_eq!(
        call("POST", &path, "[]").await,
        error(400, "tier is required")
    );
    assert_eq!(
        call("POST", &path, "null").await,
        error(400, "pick Spotlight, Featured or Premier")
    );
    assert_eq!(
        call("DELETE", &path, "").await,
        error(404, "this listing has no active boost")
    );
    let bought = call("POST", &path, r#"{"tier":"premier","auto_renew":true}"#).await;
    assert_eq!(bought.0, 200);
    assert_eq!(bought.1["tier"], "premier");
    assert!(bought.1.get("host_id").is_none() && bought.1.get("payment_intent_id").is_none());
    assert_eq!(
        call("POST", &path, r#"{"tier":"premier"}"#).await,
        error(409, "this listing is already boosted")
    );
    assert_eq!(call("DELETE", &path, "").await.1["auto_renew"], false);
    assert_eq!(call("PUT", &path, "").await.1["auto_renew"], true);
    assert_eq!(call("GET", "/boosts", "").await.0, 200);
    test.charger.state().fails = Some(ChargeFails::Unknown);
    test.store.state().boosts.clear();
    assert_eq!(
        call("POST", &path, r#"{"tier":"premier"}"#).await,
        error(500, "could not process the boost, try again")
    );
}

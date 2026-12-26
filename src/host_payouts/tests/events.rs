use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::any;
use chrono::{DateTime, TimeDelta, Utc};
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

use super::super::signature::{Signature, sign};
use super::super::*;

const BODY: &str = r#"{"id":"evt_1","type":"account.updated","livemode":true}"#;

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_798_000_000, 0).unwrap()
}

fn accepted(header: &str, secret: &str, body: &str) -> bool {
    Signature::parse(header).is_some_and(|signature| {
        signature.is_recent(now()) && signature.matches(secret, body.as_bytes())
    })
}

#[test]
fn only_a_fresh_signature_over_the_exact_body_is_accepted() {
    let header = sign("whsec_a", now(), BODY);
    assert!(accepted(&header, "whsec_a", BODY));
    assert!(!accepted(&header, "whsec_b", BODY));
    assert!(!accepted(&header, "", BODY));
    assert!(!accepted(&header, "whsec_a", &format!("{BODY} ")));
    assert!(!accepted(&sign("", now(), BODY), "", BODY));

    for (seconds, wanted) in [(-300, true), (-301, false), (300, true), (301, false)] {
        let at = now() + TimeDelta::seconds(seconds);
        assert_eq!(
            accepted(&sign("whsec_a", at, BODY), "whsec_a", BODY),
            wanted,
            "{seconds}"
        );
    }
}

#[test]
fn the_signature_matches_one_worked_out_by_another_tool() {
    let header = "t=1798000000,v1=5c59a7af809c2c5c46d061fed04d8a161bb3bd70036596f401069d4bf673e3a6";
    assert!(accepted(header, "whsec_a", BODY));
}

#[test]
fn every_v1_value_is_tried_and_other_entries_are_ignored() {
    let good = sign("whsec_a", now(), BODY);
    let (time, signature) = good.split_once(",v1=").unwrap();
    let wrong = "0".repeat(64);
    for header in [
        format!("{time},v1={wrong},v1={signature}"),
        format!("{time},v1={signature},v1={wrong}"),
        format!("v0={wrong},v1=nonsense,v1={signature},secret=whsec_x,{time}"),
    ] {
        assert!(accepted(&header, "whsec_a", BODY), "{header}");
    }
    for header in [
        String::new(),
        time.to_owned(),
        format!("v1={signature}"),
        format!("{time},v0={signature}"),
        format!("t=soon,v1={signature}"),
        format!("{time},v1={wrong}"),
        format!("{time},v1={}", &signature[..32]),
    ] {
        assert!(!accepted(&header, "whsec_a", BODY), "{header}");
    }
}

fn endpoint(live: bool) -> Router {
    let pool = PgPoolOptions::new()
        .acquire_timeout(Duration::from_millis(100))
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap();
    let receiver = EventReceiver::new(
        PostgresStore::new(pool),
        vec![
            (Feed::Platform, "whsec_platform".to_owned()),
            (Feed::Connected, "whsec_connected".to_owned()),
        ],
        live,
    );
    Router::new().fallback_service(any(webhook).with_state(Arc::new(receiver)))
}

async fn post(router: Router, signature: &str, body: String) -> StatusCode {
    let request = Request::post("/webhooks/stripe")
        .header("stripe-signature", signature)
        .body(Body::from(body))
        .unwrap();
    router.oneshot(request).await.unwrap().status()
}

#[tokio::test]
async fn the_endpoint_answers_by_what_went_wrong() {
    let signed = |secret: &str, body: &str| sign(secret, Utc::now(), body);
    let old = sign("whsec_platform", Utc::now() - TimeDelta::minutes(6), BODY);
    let huge = " ".repeat((512 << 10) + 1);
    for (name, live, signature, body, wanted) in [
        ("no signature", true, String::new(), BODY, 400),
        ("wrong secret", true, signed("whsec_other", BODY), BODY, 400),
        ("too old", true, old, BODY, 400),
        (
            "not an event",
            true,
            signed("whsec_platform", "[]"),
            "[]",
            400,
        ),
        (
            "too large",
            true,
            signed("whsec_platform", &huge),
            &huge,
            413,
        ),
        (
            "other mode",
            false,
            signed("whsec_connected", BODY),
            BODY,
            200,
        ),
        (
            "database down",
            true,
            signed("whsec_connected", BODY),
            BODY,
            500,
        ),
    ] {
        let status = post(endpoint(live), &signature, body.to_owned()).await;
        assert_eq!(status.as_u16(), wanted, "{name}");
    }
}

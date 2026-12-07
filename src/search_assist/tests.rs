use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, Utc};

use super::service::{bookable_dates, interpretation_schema};
use super::*;
use crate::screening::MessagesClient;
use crate::screening::tests::{Received, message, provider};

fn test_now() -> DateTime<Utc> {
    "2026-11-30T15:00:00Z".parse().expect("time")
}

fn date(value: &str) -> NaiveDate {
    value.parse().expect("date")
}

async fn answering(stop_reason: &str, text: &str) -> (SearchAssistService, Arc<Mutex<Received>>) {
    let (url, received) = provider(vec![(StatusCode::OK, message(stop_reason, text))]).await;
    let client = MessagesClient::with_base_url(&url, "test-key", "", 0);
    let mut service = SearchAssistService::with_client(client);
    service.now = Box::new(test_now);
    (service, received)
}

fn query(text: &str, today: &str) -> Query {
    Query {
        text: text.to_owned(),
        today: today.to_owned(),
    }
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_owned()).collect()
}

#[tokio::test]
async fn interpreting_returns_the_search_settings() {
    let (service, received) = answering(
        "end_turn",
        r#"{"place":" Gatlinburg, TN ","check_in":"2026-12-11","check_out":"2026-12-13","flexible_length":"","flexible_months":[],"adults":6,"children":0,"infants":0,"pets":1,"min_nightly_usd":0,"max_nightly_usd":200,"stay_type":"any","property_type":"cabin","amenities":["hot_tub","pets_allowed"],"unmatched":["quiet"]}"#,
    )
    .await;
    let got = service
        .interpret(query("cabin in gatlinburg <hot tub>", "2026-11-30"))
        .await
        .expect("interpretation");
    let expected = Interpretation {
        place: "Gatlinburg, TN".to_owned(),
        check_in: "2026-12-11".to_owned(),
        check_out: "2026-12-13".to_owned(),
        adults: 6,
        pets: 1,
        max_nightly_usd: 200,
        stay_type: "any".to_owned(),
        property_type: "cabin".to_owned(),
        amenities: strings(&["hot_tub", "pets_allowed"]),
        unmatched: strings(&["quiet"]),
        ..Interpretation::default()
    };
    assert_eq!(got, expected);
    let sent = received.lock().expect("received").body.clone();
    assert!(
        sent.starts_with(r#"{"max_tokens":4000,"messages":[{"content":[{"text":"{\"today\":\"2026-11-30\",\"weekday\":\"Monday\",\"guest_request\":\"cabin in gatlinburg \\u003chot tub\\u003e\"}","type":"text"}],"role":"user"}],"model":"claude-opus-5-5","fallbacks":"default","output_config":{"effort":"low""#),
        "{sent}"
    );
    assert!(sent.contains("hot_tub"));
}

#[test]
fn the_schema_requires_every_property_in_order() {
    assert_eq!(
        interpretation_schema()["required"],
        serde_json::json!([
            "adults",
            "amenities",
            "check_in",
            "check_out",
            "children",
            "flexible_length",
            "flexible_months",
            "infants",
            "max_nightly_usd",
            "min_nightly_usd",
            "pets",
            "place",
            "property_type",
            "stay_type",
            "unmatched"
        ])
    );
}

#[tokio::test]
async fn interpreting_drops_settings_the_search_cannot_use() {
    let (service, _) = answering(
        "end_turn",
        r#"{"place":"Austin","check_in":"2026-11-01","check_out":"2026-11-03","flexible_length":"fortnight","flexible_months":[3,3,13,0],"adults":900,"children":-2,"infants":0,"pets":0,"min_nightly_usd":500,"max_nightly_usd":200,"stay_type":"castle","property_type":"igloo","amenities":["moat","wifi","wifi"],"unmatched":["", "  "]}"#,
    )
    .await;
    let got = service
        .interpret(query("somewhere nice", "2026-11-30"))
        .await
        .expect("interpretation");
    let expected = Interpretation {
        place: "Austin".to_owned(),
        flexible_months: vec![3],
        adults: 50,
        max_nightly_usd: 200,
        stay_type: "any".to_owned(),
        amenities: strings(&["wifi"]),
        ..Interpretation::default()
    };
    assert_eq!(got, expected);
}

#[test]
fn only_bookable_dates_are_kept() {
    let today = date("2026-11-30");
    for (check_in, check_out, wanted_in, wanted_out) in [
        ("2026-11-30", "2026-12-02", "2026-11-30", "2026-12-02"),
        ("2026-11-29", "2026-12-02", "", ""),
        ("2026-12-05", "2026-12-04", "2026-12-05", ""),
        ("2026-12-05", "2026-12-05", "2026-12-05", ""),
        ("2031-01-01", "2031-01-03", "", ""),
        ("2026-12-05", "2028-01-01", "2026-12-05", ""),
        ("next friday", "", "", ""),
        ("", "2026-12-05", "", ""),
        ("2026-12-30", "2027-01-02", "2026-12-30", "2027-01-02"),
    ] {
        assert_eq!(
            bookable_dates(check_in, check_out, today),
            (wanted_in.to_owned(), wanted_out.to_owned()),
            "{check_in} {check_out}"
        );
    }
}

#[test]
fn a_guest_date_far_from_the_servers_clock_is_ignored() {
    let client = MessagesClient::with_base_url("http://127.0.0.1:1", "test-key", "", 0);
    let mut service = SearchAssistService::with_client(client);
    service.now = Box::new(test_now);
    for (claimed, expected) in [
        ("2026-11-29", "2026-11-29"),
        ("2026-12-01", "2026-12-01"),
        ("1999-01-01", "2026-11-30"),
        ("", "2026-11-30"),
    ] {
        assert_eq!(service.guest_date(claimed), date(expected), "{claimed}");
    }
}

#[tokio::test]
async fn empty_and_overlong_queries_never_call_the_model() {
    for text in [String::new(), "   ".to_owned(), "a".repeat(301)] {
        let (service, received) = answering("end_turn", "{}").await;
        let outcome = service.interpret(query(&text, "")).await;
        assert!(matches!(outcome, Err(Error::InvalidQuery)));
        assert_eq!(received.lock().expect("received").calls, 0);
    }
}

#[tokio::test]
async fn an_unusable_answer_is_reported() {
    let nothing = r#"{"place":"","check_in":"","check_out":"","flexible_length":"","flexible_months":[],"adults":0,"children":0,"infants":0,"pets":0,"min_nightly_usd":0,"max_nightly_usd":0,"stay_type":"any","amenities":[],"unmatched":["tell me a joke"]}"#;
    for (stop_reason, text) in [
        ("end_turn", nothing),
        ("end_turn", "sure thing"),
        ("refusal", ""),
        ("max_tokens", r#"{"place":"#),
    ] {
        let (service, _) = answering(stop_reason, text).await;
        let outcome = service.interpret(query("hello", "")).await;
        assert!(
            matches!(outcome, Err(Error::NotUnderstood(_))),
            "{outcome:?}"
        );
    }
}

#[test]
fn smart_search_stays_off_unless_switched_on_with_a_key() {
    for (toggle, key, enabled) in [
        ("true", "key", true),
        (" true ", "key", true),
        ("", "key", false),
        ("false", "key", false),
        ("yes", "key", false),
        ("true", "", false),
        ("", "", false),
    ] {
        let config = config_from_lookup(|name| {
            match name {
                "SMART_SEARCH_ENABLED" => toggle,
                "ANTHROPIC_API_KEY" => key,
                _ => "",
            }
            .to_owned()
        });
        assert_eq!(config.is_some(), enabled, "{toggle:?} {key:?}");
    }
}

#[derive(Clone, Copy)]
enum Outcome {
    Answers,
    BadQuery,
    NotUnderstood,
    Down,
}

#[async_trait]
impl Interpreter for Outcome {
    async fn interpret(&self, _: Query) -> Result<Interpretation, Error> {
        match self {
            Outcome::Answers => Ok(Interpretation {
                place: "Austin".to_owned(),
                ..Interpretation::default()
            }),
            Outcome::BadQuery => Err(Error::InvalidQuery),
            Outcome::NotUnderstood => Err(Error::NotUnderstood(String::new())),
            Outcome::Down => Err(Error::AssistantFails("secret detail".to_owned())),
        }
    }
}

#[tokio::test]
async fn the_interpret_endpoint_answers_each_case() {
    let too_large = format!(r#"{{"query":"{}"}}"#, "a".repeat(4 << 10));
    for (body, outcome, status, reply) in [
        (
            r#"{"query":"austin","today":"2026-11-30"}"#,
            Outcome::Answers,
            StatusCode::OK,
            r#""place":"Austin""#,
        ),
        (
            r#"{"query":"austin","user":"1"}"#,
            Outcome::Answers,
            StatusCode::BAD_REQUEST,
            "invalid JSON",
        ),
        (
            r#"{"query":"austin"}{}"#,
            Outcome::Answers,
            StatusCode::BAD_REQUEST,
            "invalid JSON",
        ),
        (
            too_large.as_str(),
            Outcome::Answers,
            StatusCode::BAD_REQUEST,
            "invalid JSON",
        ),
        (
            r#"{"query":""}"#,
            Outcome::BadQuery,
            StatusCode::BAD_REQUEST,
            "300 characters",
        ),
        (
            r#"{"query":"hm"}"#,
            Outcome::NotUnderstood,
            StatusCode::UNPROCESSABLE_ENTITY,
            "couldn't read",
        ),
        (
            r#"{"query":"austin"}"#,
            Outcome::Down,
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
        ),
    ] {
        let interpreter: Arc<dyn Interpreter> = Arc::new(outcome);
        let response = interpret(State(interpreter), Body::from(body.to_owned())).await;
        assert_eq!(response.status(), status);
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains(reply), "{text}");
        assert!(!text.contains("secret detail"));
    }
}

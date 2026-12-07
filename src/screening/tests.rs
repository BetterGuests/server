use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::{Value, json};

use super::*;
use crate::listings::PhotoRefusal;

#[derive(Default)]
pub(crate) struct Received {
    pub body: String,
    pub headers: HeaderMap,
    pub calls: usize,
}

#[derive(Clone)]
struct Provider {
    received: Arc<Mutex<Received>>,
    answers: Arc<Mutex<Vec<(StatusCode, String)>>>,
}

async fn answer(
    State(provider): State<Provider>,
    headers: HeaderMap,
    body: String,
) -> impl IntoResponse {
    let mut received = provider.received.lock().expect("received");
    received.body = body;
    received.headers = headers;
    received.calls += 1;
    let mut answers = provider.answers.lock().expect("answers");
    let (status, body) = if answers.len() > 1 {
        answers.remove(0)
    } else {
        answers[0].clone()
    };
    (
        status,
        [
            (header::CONTENT_TYPE.as_str(), "application/json"),
            ("retry-after-ms", "1"),
        ],
        body,
    )
}

pub(crate) async fn provider(answers: Vec<(StatusCode, String)>) -> (String, Arc<Mutex<Received>>) {
    let received = Arc::new(Mutex::new(Received::default()));
    let state = Provider {
        received: received.clone(),
        answers: Arc::new(Mutex::new(answers)),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let address = listener.local_addr().expect("address");
    let app = Router::new().fallback(answer).with_state(state);
    tokio::spawn(async move { axum::serve(listener, app).await });
    (format!("http://{address}"), received)
}

pub(crate) fn message(stop_reason: &str, text: &str) -> String {
    let content = if text.is_empty() {
        json!([])
    } else {
        json!([{ "type": "text", "text": text }])
    };
    json!({
        "id": "msg_1", "type": "message", "role": "assistant", "model": anthropic::MODEL,
        "stop_reason": stop_reason, "content": content,
        "usage": { "input_tokens": 1, "output_tokens": 1 },
    })
    .to_string()
}

async fn answering(
    status: StatusCode,
    stop_reason: &str,
    text: &str,
) -> (ScreeningService, Arc<Mutex<Received>>) {
    let (url, received) = provider(vec![(status, message(stop_reason, text))]).await;
    let client = MessagesClient::with_base_url(&url, "test-key", "", 0);
    (ScreeningService::with_client(client), received)
}

#[tokio::test]
async fn screening_reads_the_verdict() {
    for (stop_reason, text, expected) in [
        ("end_turn", r#"{"category":"property"}"#, None),
        (
            "end_turn",
            r#"{"category":"explicit"}"#,
            Some(PhotoRefusal::EXPLICIT),
        ),
        (
            "end_turn",
            r#"{"category":"unrelated"}"#,
            Some(PhotoRefusal::UNRELATED),
        ),
        ("refusal", "", Some(PhotoRefusal::UNSAFE)),
    ] {
        let (service, _) = answering(StatusCode::OK, stop_reason, text).await;
        let refusal = service.screen(b"photo", "image/jpeg").await;
        assert_eq!(refusal.expect("verdict"), expected, "{text}");
    }
}

#[tokio::test]
async fn screening_never_accepts_a_photo_without_a_verdict() {
    for (status, stop_reason, text) in [
        (StatusCode::INTERNAL_SERVER_ERROR, "end_turn", ""),
        (StatusCode::OK, "end_turn", ""),
        (StatusCode::OK, "max_tokens", r#"{"category":"property"}"#),
        (StatusCode::OK, "end_turn", r#"{"category":"fine"}"#),
        (StatusCode::OK, "end_turn", "property"),
    ] {
        let (service, _) = answering(status, stop_reason, text).await;
        let outcome = service.screen(b"photo", "image/jpeg").await;
        assert!(outcome.is_err(), "{status} {stop_reason} {text}");
    }
}

#[tokio::test]
async fn screening_sends_the_photo_and_constrains_the_answer() {
    let (service, received) =
        answering(StatusCode::OK, "end_turn", r#"{"category":"property"}"#).await;
    service
        .screen(b"photo", "image/png")
        .await
        .expect("verdict");
    let received = received.lock().expect("received");
    assert!(received.body.starts_with(r#"{"max_tokens":4096,"messages":[{"content":[{"source":{"data":"cGhvdG8=","media_type":"image/png","type":"base64"},"type":"image"},{"text":"Categorize this photo.","type":"text"}],"role":"user"}],"model":"claude-opus-5-5","fallbacks":"default","output_config":{"effort":"low","format":{"schema":{"additionalProperties":false,"properties":{"category":{"enum":["contact_details","explicit","hateful","personal_information","property","unrelated","violent"],"type":"string"}},"required":["category"],"type":"object"},"type":"json_schema"}},"system":[{"text":"You screen photos"#), "{}", received.body);
    let body: Value = serde_json::from_str(&received.body).expect("json");
    assert_eq!(body["system"][0]["type"], "text");
    assert_eq!(received.headers["authorization"], "Bearer test-key");
    assert_eq!(received.headers["anthropic-version"], "2026-10-21");
    assert_eq!(
        received.headers["anthropic-beta"],
        "server-side-fallback-2026-07-01"
    );
    assert!(!received.headers.contains_key("anthropic-workspace-id"));
}

#[tokio::test]
async fn a_failed_request_is_tried_once_more() {
    let (url, received) = provider(vec![
        (StatusCode::TOO_MANY_REQUESTS, "{}".to_owned()),
        (
            StatusCode::OK,
            message("end_turn", r#"{"category":"property"}"#),
        ),
    ])
    .await;
    let client = MessagesClient::with_base_url(&url, "test-key", "", 1);
    let service = ScreeningService::with_client(client);
    service
        .screen(b"photo", "image/jpeg")
        .await
        .expect("verdict after retry");
    assert_eq!(received.lock().expect("received").calls, 2);
}

#[test]
fn screening_is_off_without_a_key() {
    assert_eq!(config_from_lookup(|_| "  ".to_owned()), None);
}

#[tokio::test]
async fn an_unscoped_key_names_its_workspace() {
    let (url, received) = provider(vec![(StatusCode::BAD_REQUEST, "{}".to_owned())]).await;
    let config = config_from_lookup(|name| {
        match name {
            "ANTHROPIC_API_KEY" => "key",
            "ANTHROPIC_WORKSPACE_ID" => " wrkspc_1 ",
            _ => "",
        }
        .to_owned()
    })
    .expect("config");
    let client = MessagesClient::with_base_url(&url, &config.api_key, &config.workspace_id, 0);
    let outcome = ScreeningService::with_client(client)
        .screen(b"photo", "image/jpeg")
        .await;
    assert!(outcome.is_err());
    let received = received.lock().expect("received");
    assert_eq!(received.headers["anthropic-workspace-id"], "wrkspc_1");
}

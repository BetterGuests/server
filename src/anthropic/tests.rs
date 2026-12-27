use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use serde_json::json;

use super::*;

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
        "id": "msg_1", "type": "message", "role": "assistant", "model": MODEL,
        "stop_reason": stop_reason, "content": content,
        "usage": { "input_tokens": 1, "output_tokens": 1 },
    })
    .to_string()
}

fn question() -> MessageRequest {
    let content = json!([{ "text": "How was it?", "type": "text" }]);
    MessageRequest::structured(64, "Answer briefly.", content, json!({ "type": "object" }))
}

#[tokio::test]
async fn a_request_carries_the_key_and_version() {
    let (url, received) = provider(vec![(StatusCode::OK, message("end_turn", "{}"))]).await;
    let client = MessagesClient::with_base_url(&url, "test-key", "", 0);
    let answer = client.create(&question()).await.expect("answer");
    assert_eq!(answer.first_text(), Some("{}"));
    let received = received.lock().expect("received");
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
        (StatusCode::OK, message("end_turn", "{}")),
    ])
    .await;
    let client = MessagesClient::with_base_url(&url, "test-key", "", 1);
    client
        .create(&question())
        .await
        .expect("answer after retry");
    assert_eq!(received.lock().expect("received").calls, 2);
}

#[tokio::test]
async fn an_unscoped_key_names_its_workspace() {
    let (url, received) = provider(vec![(StatusCode::BAD_REQUEST, "{}".to_owned())]).await;
    let client = MessagesClient::with_base_url(&url, "key", "wrkspc_1", 0);
    assert!(client.create(&question()).await.is_err());
    let received = received.lock().expect("received");
    assert_eq!(received.headers["anthropic-workspace-id"], "wrkspc_1");
}

use std::sync::{Arc, Mutex};

use agent_service::{Config, router};
use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, Method, Request, StatusCode, Uri},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const LISTING: &str = "11111111-2222-3333-4444-555555555555";

type Hits = Arc<Mutex<Vec<(Method, String, HeaderMap)>>>;

async fn fake_api(
    State(hits): State<Hits>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
) -> String {
    hits.lock()
        .unwrap()
        .push((method, uri.to_string(), headers));
    json!({ "total_cents": 20000 }).to_string()
}

async fn service() -> (Router, Hits) {
    let hits = Hits::default();
    let upstream = Router::new().fallback(fake_api).with_state(hits.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let app = router(Config {
        api_url,
        metadata_url: "https://api.example.com/.well-known/oauth-protected-resource".into(),
        confirm_secret: "0123456789abcdef0123456789abcdef".into(),
        service_secret: "fedcba9876543210fedcba9876543210".into(),
    })
    .unwrap();
    (app, hits)
}

async fn send(app: &Router, authorization: &str, message: Value) -> (StatusCode, HeaderMap, Value) {
    let mut request = Request::post("/mcp");
    if !authorization.is_empty() {
        request = request.header("authorization", authorization);
    }
    let response = app
        .clone()
        .oneshot(request.body(Body::from(message.to_string())).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (parts.status, parts.headers, value)
}

async fn call(app: &Router, authorization: &str, tool: &str, arguments: Value) -> String {
    let message = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": tool, "arguments": arguments },
    });
    let (_, _, body) = send(app, authorization, message).await;
    body["result"]["content"][0]["text"]
        .as_str()
        .unwrap()
        .to_owned()
}

fn booking(token: &str, total: i64, confirmed: bool) -> Value {
    json!({
        "listing_id": LISTING, "check_in": "2026-12-10", "check_out": "2026-12-12",
        "expected_total_cents": total, "confirmation_token": token, "guest_confirmed": confirmed,
    })
}

async fn quote_token(app: &Router, authorization: &str) -> String {
    let dates =
        json!({ "listing_id": LISTING, "check_in": "2026-12-10", "check_out": "2026-12-12" });
    let quoted = call(app, authorization, "get_quote", dates).await;
    let quoted: Value = serde_json::from_str(&quoted).unwrap();
    quoted["confirmation_token"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn every_tool_is_listed_with_a_title_hint_and_valid_schema() {
    let (app, _) = service().await;
    let (_, _, body) = send(
        &app,
        "",
        json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }),
    )
    .await;
    let tools = body["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 6);
    for tool in tools {
        assert!(tool["title"].is_string(), "{tool}");
        assert!(tool["annotations"]["readOnlyHint"].is_boolean(), "{tool}");
        assert!(tool["inputSchema"]["required"].is_array(), "{tool}");
    }
}

#[tokio::test]
async fn booking_needs_a_confirmed_quote_for_this_guest() {
    let (app, hits) = service().await;
    let token = quote_token(&app, "Bearer a").await;
    hits.lock().unwrap().clear();
    for (name, authorization, arguments) in [
        ("not confirmed", "Bearer a", booking(&token, 20000, false)),
        (
            "forged token",
            "Bearer a",
            booking("9999999999.deadbeef", 20000, true),
        ),
        ("changed price", "Bearer a", booking(&token, 100, true)),
        ("different guest", "Bearer b", booking(&token, 20000, true)),
        ("no token", "Bearer a", booking("", 20000, true)),
    ] {
        let out = call(&app, authorization, "book_stay", arguments).await;
        assert!(out.contains("Not booked"), "{name}: {out}");
    }
    assert!(hits.lock().unwrap().is_empty());

    call(&app, "Bearer a", "book_stay", booking(&token, 20000, true)).await;
    let hits = hits.lock().unwrap();
    let (method, path, headers) = &hits[0];
    assert_eq!((method, path.as_str()), (&Method::POST, "/api/v1/bookings"));
    assert_eq!(headers["authorization"], "Bearer a");
    assert_eq!(
        headers["x-agent-service-secret"],
        "fedcba9876543210fedcba9876543210"
    );
}

#[tokio::test]
async fn private_tools_ask_the_app_to_sign_in() {
    let (app, hits) = service().await;
    let message = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "list_my_bookings" },
    });
    let (status, headers, _) = send(&app, "", message).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(
        headers["www-authenticate"]
            .to_str()
            .unwrap()
            .contains("resource_metadata=")
    );
    assert!(hits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tool_input_cannot_steer_the_path() {
    let (app, hits) = service().await;
    let out = call(
        &app,
        "",
        "get_listing",
        json!({ "listing_id": "../../admin" }),
    )
    .await;
    assert_eq!(out, "listing_id is required");
    assert!(hits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn notifications_get_no_answer() {
    let (app, _) = service().await;
    let message = json!({ "jsonrpc": "2.0", "method": "notifications/initialized" });
    assert_eq!(send(&app, "", message).await.0, StatusCode::ACCEPTED);
}

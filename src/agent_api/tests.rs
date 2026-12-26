use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, Request};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::any;
use chrono::Utc;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;

const LISTING: &str = "123e4567-e89b-12d3-a456-426614174000";
const METADATA: &str = "https://api.example/.well-known/oauth-protected-resource";

const WEB: &str = "https://stays.example/";

type Hits = Arc<Mutex<Vec<String>>>;

fn upstream(hits: Hits, status: StatusCode, body: &'static str) -> Router {
    Router::new().fallback(move |request: Request| {
        let hits = hits.clone();
        async move {
            let header = |name: &str| {
                request
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_owned()
            };
            let line = format!(
                "{} {} auth={}",
                request.method(),
                request.uri().path(),
                header("authorization")
            );
            hits.lock().unwrap().push(line);
            (status, body)
        }
    })
}

fn server(hits: &Hits) -> Arc<McpServer> {
    let server = Arc::new(McpServer::new(METADATA, b"k".to_vec(), WEB));
    server.set_upstream(upstream(
        hits.clone(),
        StatusCode::OK,
        r#"{"total_cents":20000}"#,
    ));
    server
}

struct Answer {
    status: u16,
    headers: HeaderMap,
    body: String,
}

async fn send(server: &Arc<McpServer>, request: Request) -> Answer {
    let app = Router::new()
        .route("/mcp", any(mcp))
        .with_state(server.clone());
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    Answer {
        status,
        headers,
        body: String::from_utf8(bytes.to_vec()).unwrap(),
    }
}

async fn rpc(server: &Arc<McpServer>, auth: &str, body: &str) -> Answer {
    let mut builder = Request::builder().method("POST").uri("/mcp");
    if !auth.is_empty() {
        builder = builder.header("authorization", auth);
    }
    send(server, builder.body(Body::from(body.to_owned())).unwrap()).await
}

async fn call(server: &Arc<McpServer>, auth: &str, tool: &str, arguments: &str) -> Answer {
    let body = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{arguments}}}}}"#
    );
    rpc(server, auth, &body).await
}

fn quote_arguments() -> String {
    format!(r#"{{"listing_id":"{LISTING}","check_in":"2026-12-10","check_out":"2026-12-12"}}"#)
}

fn quote_from(answer: &Answer) -> Value {
    let body: Value = serde_json::from_str(&answer.body).unwrap();
    serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap()
}

async fn quote_token(server: &Arc<McpServer>, auth: &str) -> String {
    let answer = call(server, auth, "get_quote", &quote_arguments()).await;
    let quote = quote_from(&answer);
    assert_eq!(quote["confirmation_valid_minutes"], 15);
    quote["confirmation_token"].as_str().unwrap().to_owned()
}

async fn book(
    server: &Arc<McpServer>,
    auth: &str,
    token: &str,
    total: i64,
    confirmed: bool,
) -> String {
    let arguments = json!({
        "listing_id": LISTING,
        "check_in": "2026-12-10",
        "check_out": "2026-12-12",
        "expected_total_cents": total,
        "confirmation_token": token,
        "guest_confirmed": confirmed,
    });
    call(server, auth, "book_stay", &arguments.to_string())
        .await
        .body
}

#[tokio::test]
async fn booking_needs_a_confirmed_quote_for_this_guest() {
    let hits = Hits::default();
    let server = server(&hits);
    let token = quote_token(&server, "Bearer a").await;
    hits.lock().unwrap().clear();

    for (name, auth, token, total, confirmed) in [
        ("not confirmed", "Bearer a", token.as_str(), 20000, false),
        (
            "forged token",
            "Bearer a",
            "9999999999.deadbeef",
            20000,
            true,
        ),
        ("changed price", "Bearer a", token.as_str(), 100, true),
        ("different guest", "Bearer b", token.as_str(), 20000, true),
        ("no token", "Bearer a", "", 20000, true),
    ] {
        let out = book(&server, auth, token, total, confirmed).await;
        assert!(out.contains("Not booked"), "{name}: booked anyway: {out}");
    }
    assert!(hits.lock().unwrap().is_empty(), "reached upstream");
    let out = book(&server, "Bearer a", &token, 20000, true).await;
    assert!(!out.contains("Not booked"), "valid booking refused: {out}");
    assert_eq!(
        *hits.lock().unwrap(),
        vec!["POST /api/v1/bookings auth=Bearer a".to_owned()]
    );
}

#[tokio::test]
async fn an_expired_quote_is_refused() {
    let hits = Hits::default();
    let token = quote_token(&server(&hits), "Bearer a").await;
    let later = Arc::new(McpServer::with_clock(METADATA, b"k".to_vec(), WEB, || {
        Utc::now() + std::time::Duration::from_secs(16 * 60)
    }));
    later.set_upstream(upstream(hits, StatusCode::OK, "{}"));
    let out = book(&later, "Bearer a", &token, 20000, true).await;
    assert!(out.contains("expired"), "{out}");
}

#[tokio::test]
async fn sign_in_required_returns_401_with_metadata() {
    let hits = Hits::default();
    let server = server(&hits);
    let answer = call(&server, "", "list_my_bookings", "{}").await;
    assert_eq!(answer.status, 401);
    assert_eq!(
        answer.headers["www-authenticate"],
        format!("Bearer resource_metadata=\"{METADATA}\", scope=\"stays\"").as_str()
    );
    assert!(answer.body.contains("not signed in"));
    assert!(hits.lock().unwrap().is_empty());
    let search = call(&server, "", "search_stays", r#"{"query":"Lisbon"}"#).await;
    assert_eq!(search.status, 200);
}

#[tokio::test]
async fn a_listing_id_cannot_escape_the_path() {
    let hits = Hits::default();
    let server = server(&hits);
    let out = call(&server, "", "get_listing", r#"{"listing_id":"../admin"}"#)
        .await
        .body;
    assert!(out.contains(r#""isError":true"#), "{out}");
    assert!(hits.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_protocol_envelope_matches_the_previous_server() {
    let server = server(&Hits::default());
    let parse = rpc(&server, "", "[1]").await;
    assert_eq!(
        parse.body,
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"parse error\"}}\n"
    );
    for notification in [r#"{"jsonrpc":"2.0","method":"ping"}"#, "null"] {
        let answer = rpc(&server, "", notification).await;
        assert_eq!(answer.status, 202);
        assert!(answer.body.is_empty());
    }
    let ping = rpc(&server, "", r#"{"id":null,"method":"ping"}"#).await;
    assert_eq!(
        ping.body,
        "{\"jsonrpc\":\"2.0\",\"id\":null,\"result\":{}}\n"
    );
    let unknown = rpc(&server, "", r#"{"id":"x","method":"nope"}"#).await;
    assert_eq!(
        unknown.body,
        "{\"jsonrpc\":\"2.0\",\"id\":\"x\",\"error\":{\"code\":-32601,\"message\":\"method not found\"}}\n"
    );
    let missing = rpc(&server, "", r#"{"id":1,"method":"tools/call"}"#).await;
    assert!(missing.body.contains("invalid tool call"));
    let typed = call(&server, "", "search_stays", r#"{"guests":"2"}"#).await;
    assert!(typed.body.contains("invalid arguments"));
    let strange = call(&server, "", "drop_tables", "null").await;
    assert!(strange.body.contains("unknown tool"));
    let wrong_method = send(
        &server,
        Request::builder().uri("/mcp").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(wrong_method.status, 405);
    assert_eq!(wrong_method.headers["allow"], "POST");
}

#[tokio::test]
async fn every_tool_is_listed_with_its_security_schemes() {
    let server = server(&Hits::default());
    let answer = rpc(&server, "", r#"{"id":1,"method":"tools/list"}"#).await;
    let body: Value = serde_json::from_str(&answer.body).unwrap();
    let tools = body["result"]["tools"].as_array().unwrap();
    let names: Vec<&str> = tools
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "search_stays",
            "get_listing",
            "get_quote",
            "book_stay",
            "get_booking",
            "list_my_bookings"
        ]
    );
    assert_eq!(tools[0]["securitySchemes"].as_array().unwrap().len(), 2);
    assert_eq!(tools[3]["securitySchemes"].as_array().unwrap().len(), 1);
    assert_eq!(tools[5]["inputSchema"]["required"], Value::Null);
}

#[tokio::test]
async fn tool_calls_carry_the_callers_address_and_report_upstream_failures() {
    let seen: Hits = Hits::default();
    let recorded = seen.clone();
    let server = Arc::new(McpServer::new(METADATA, Vec::new(), WEB));
    server.set_upstream(Router::new().fallback(move |request: Request| {
        let recorded = recorded.clone();
        async move {
            let address = request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.to_string())
                .unwrap_or_default();
            recorded.lock().unwrap().push(format!(
                "{} {address} {:?}",
                request.uri(),
                request.headers().get("x-real-ip")
            ));
            (StatusCode::CONFLICT, "taken")
        }
    }));
    let mut request = Request::builder()
        .method("POST")
        .uri("/mcp")
        .header("x-real-ip", "1.2.3.4")
        .body(Body::from(
            r#"{"id":1,"method":"tools/call","params":{"name":"search_stays","arguments":{"query":"Austin, TX","guests":2,"check_in":"2026-12-10"}}}"#,
        ))
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([10, 0, 0, 1], 4000))));
    let answer = send(&server, request).await;
    assert_eq!(answer.status, 200);
    assert!(answer.body.contains(r#""isError":true"#));
    assert!(answer.body.contains("taken"));
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            "/api/v1/listings/search?check_in=2026-12-10&guests=2&q=Austin%2C+TX 10.0.0.1:4000 Some(\"1.2.3.4\")"
                .to_owned()
        ]
    );
}

#[tokio::test]
async fn an_upstream_401_asks_the_agent_to_sign_in() {
    let server = Arc::new(McpServer::new(METADATA, b"k".to_vec(), WEB));
    let without_upstream = call(&server, "", "search_stays", "{}").await;
    assert!(without_upstream.body.contains("service unavailable"));
    server.set_upstream(upstream(Hits::default(), StatusCode::UNAUTHORIZED, ""));
    let answer = call(&server, "Bearer stale", "list_my_bookings", "{}").await;
    assert_eq!(answer.status, 401);
    assert!(answer.headers.contains_key("www-authenticate"));
}

#[tokio::test]
async fn tool_calls_are_marked_for_the_api() {
    let marked = Arc::new(Mutex::new(false));
    let server = Arc::new(McpServer::new(METADATA, b"k".to_vec(), WEB));
    let seen = marked.clone();
    server.set_upstream(Router::new().fallback(move |request: Request| {
        let seen = seen.clone();
        async move {
            *seen.lock().unwrap() = request
                .extensions()
                .get::<crate::web::FromAgentTool>()
                .is_some();
            StatusCode::OK
        }
    }));
    call(&server, "Bearer a", "list_my_bookings", "{}").await;
    assert!(*marked.lock().unwrap());
}

#[tokio::test]
async fn a_paid_place_is_booked_on_the_website() {
    let hits = Hits::default();
    let server = server(&hits);
    let token = quote_token(&server, "Bearer a").await;
    server.set_upstream(upstream(
        hits.clone(),
        StatusCode::CONFLICT,
        r#"{"error":"Update the app to book this place","code":"app_update_needed"}"#,
    ));
    let out = book(&server, "Bearer a", &token, 20000, true).await;
    assert!(
        out.contains(&format!("https://stays.example/stays/{LISTING}")),
        "{out}"
    );
    assert!(!out.contains("Update the app"), "{out}");

    server.set_upstream(upstream(
        hits,
        StatusCode::CONFLICT,
        r#"{"error":"those dates are taken"}"#,
    ));
    let out = book(&server, "Bearer a", &token, 20000, true).await;
    assert!(out.contains("those dates are taken"), "{out}");
}

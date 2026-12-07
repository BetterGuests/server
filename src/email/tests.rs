use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};

use super::service::config_from_lookup;
use super::*;

type Seen = Arc<Mutex<Vec<(HeaderMap, serde_json::Value)>>>;

async fn provider(status: StatusCode, answer: &'static str) -> (String, Seen) {
    let seen: Seen = Seen::default();
    let record = move |State(seen): State<Seen>, headers: HeaderMap, body: Bytes| async move {
        seen.lock()
            .unwrap()
            .push((headers, serde_json::from_slice(&body).unwrap()));
        (status, answer)
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let app = Router::new().fallback(record).with_state(seen.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (endpoint, seen)
}

#[tokio::test]
async fn send_posts_once_with_an_idempotency_key() {
    let (endpoint, seen) = provider(StatusCode::OK, "").await;
    let client = ResendClient::with_endpoint(
        Config {
            api_key: "re_test".to_owned(),
            from: "Better Guests <hello@example.com>".to_owned(),
            ..Config::default()
        },
        endpoint,
    );

    client
        .send(&Message {
            to: "delivered@resend.dev".to_owned(),
            subject: "Hi".to_owned(),
            text: "Body".to_owned(),
            idempotency_key: "notification/1".to_owned(),
            ..Message::default()
        })
        .await
        .unwrap();

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (headers, body) = &seen[0];
    assert_eq!(headers["authorization"], "Bearer re_test");
    assert_eq!(headers["idempotency-key"], "notification/1");
    assert_eq!(headers["user-agent"], "betterguests-api");
    assert_eq!(headers["content-type"], "application/json");
    assert_eq!(
        body,
        &serde_json::json!({
            "from": "Better Guests <hello@example.com>",
            "to": ["delivered@resend.dev"],
            "subject": "Hi",
            "text": "Body",
        })
    );
}

#[tokio::test]
async fn html_and_unsubscribe_headers_are_sent_when_present_and_sends_are_spaced() {
    let (endpoint, seen) = provider(StatusCode::OK, "").await;
    let client = ResendClient::with_endpoint(Config::default(), endpoint);
    let message = Message {
        html: "<p>Hi</p>".to_owned(),
        unsubscribe_url: "https://api.example.com/u/1".to_owned(),
        ..Message::default()
    };
    let started = Instant::now();
    client.send(&message).await.unwrap();
    client.send(&message).await.unwrap();
    assert!(started.elapsed() >= Duration::from_millis(600));

    let seen = seen.lock().unwrap();
    let body = &seen[0].1;
    assert_eq!(body["html"], "<p>Hi</p>");
    assert_eq!(
        body["headers"],
        serde_json::json!({
            "List-Unsubscribe": "<https://api.example.com/u/1>",
            "List-Unsubscribe-Post": "List-Unsubscribe=One-Click",
        })
    );
}

#[tokio::test]
async fn a_rejected_email_is_an_error_without_the_address() {
    let (endpoint, _) = provider(
        StatusCode::FORBIDDEN,
        r#"{"name":"validation_error","message":"private@example.com is not allowed"}"#,
    )
    .await;
    let client = ResendClient::with_endpoint(
        Config {
            api_key: "re_test".to_owned(),
            ..Config::default()
        },
        endpoint,
    );

    let error = client
        .send(&Message {
            to: "private@example.com".to_owned(),
            ..Message::default()
        })
        .await
        .unwrap_err();

    assert!(matches!(error, Error::Rejected { .. }));
    assert_eq!(
        error.to_string(),
        "the email provider rejected the message: status 403 validation_error"
    );
}

#[test]
fn email_is_off_without_a_key_and_strict_with_one() {
    let complete = |name: &str| match name {
        "RESEND_API_KEY" => "re_x".to_owned(),
        "EMAIL_FROM" => "Better Guests <hello@example.com>".to_owned(),
        "APP_WEB_URL" => "https://app.example.com".to_owned(),
        _ => String::new(),
    };
    assert!(matches!(config_from_lookup(|_| String::new()), Ok(None)));
    assert!(matches!(config_from_lookup(complete), Ok(Some(_))));
    for missing in ["EMAIL_FROM", "APP_WEB_URL"] {
        let result = config_from_lookup(|name| {
            if name == missing {
                String::new()
            } else {
                complete(name)
            }
        });
        assert!(result.is_err(), "accepted a config without {missing}");
    }
}

#[test]
fn addresses_and_links_are_checked_like_the_previous_server() {
    for from in [
        "hello@example.com",
        "<hello@example.com>",
        "Better Guests <hello@example.com>",
        "\"Guests, Better\" <hello@example.com>",
        "J. Doe <j.doe@example.com> (team)",
        "hello@example.com (Better Guests)",
    ] {
        assert!(super::address::is_valid(from), "{from}");
    }
    for from in [
        "",
        "Better Guests",
        "hello@",
        "a..b@example.com",
        "hello@example.com, other@example.com",
        "Better Guests <hello@example.com",
        "Better, Guests <hello@example.com>",
    ] {
        assert!(!super::address::is_valid(from), "{from}");
    }
    let with = |web: &'static str, api: &'static str| {
        config_from_lookup(move |name| match name {
            "RESEND_API_KEY" => "re_x".to_owned(),
            "EMAIL_FROM" => "hello@example.com".to_owned(),
            "APP_WEB_URL" => web.to_owned(),
            "API_PUBLIC_URL" => api.to_owned(),
            _ => String::new(),
        })
    };
    assert!(with("http://localhost:3000", "https://api.example.com").is_ok());
    assert!(matches!(
        with("http://app.example.com", ""),
        Err(Error::InvalidWebUrl)
    ));
    assert!(matches!(
        with("localhost:3000", ""),
        Err(Error::InvalidWebUrl)
    ));
    assert!(matches!(
        with("https://app.example.com", "http://api.example.com"),
        Err(Error::InvalidApiUrl)
    ));
}

use axum::Router;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;

use super::super::*;
use crate::public_web;

async fn serve() -> String {
    let router = Router::new()
        .route(
            "/feed",
            get(|headers: HeaderMap| async move {
                format!(
                    "{}|{}",
                    headers[header::ACCEPT].to_str().unwrap(),
                    headers[header::USER_AGENT].to_str().unwrap()
                )
            }),
        )
        .route("/missing", get(|| async { StatusCode::NOT_FOUND }))
        .route(
            "/huge",
            get(|| async { vec![b'a'; MAX_FEED_BYTES + 1].into_response() }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, router).await });
    format!("http://{address}")
}

#[tokio::test]
async fn a_feed_is_asked_for_as_a_calendar_and_bounded_in_size() {
    let base = serve().await;
    let fetcher = WebFetcher::new(public_web::Client::unrestricted(reqwest::Client::new()));
    assert_eq!(
        fetcher.fetch(&format!("{base}/feed")).await.unwrap(),
        b"text/calendar, text/plain;q=0.8|BetterGuests-Calendar/1.0"
    );
    assert!(matches!(
        fetcher.fetch(&format!("{base}/missing")).await,
        Err(Error::Unreachable)
    ));
    assert!(matches!(
        fetcher.fetch(&format!("{base}/huge")).await,
        Err(Error::TooLarge)
    ));
}

#[tokio::test]
async fn a_private_address_is_never_opened() {
    let fetcher = WebFetcher::new(public_web::Client::new(CALENDAR_FETCH_DEADLINE).unwrap());
    assert!(matches!(
        fetcher.fetch("https://127.0.0.1/a.ics").await,
        Err(Error::Unreachable)
    ));
}

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::Utc;

use super::Receiver;
use super::service::Refusal;
use crate::web;

const MAX_EVENT_BYTES: usize = 512 << 10;

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    ["svix", "webhook"]
        .iter()
        .find_map(|prefix| headers.get(format!("{prefix}-{name}")))
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

pub async fn webhook(
    State(receiver): State<Arc<Receiver>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(body) = web::read_body(body, MAX_EVENT_BYTES).await else {
        return web::error(StatusCode::PAYLOAD_TOO_LARGE, "the event is too large");
    };
    let outcome = receiver
        .receive(
            header(&headers, "id"),
            header(&headers, "timestamp"),
            header(&headers, "signature"),
            &body,
            Utc::now(),
        )
        .await;
    match outcome {
        Ok(()) => web::json(StatusCode::OK, &serde_json::json!({ "received": true })),
        Err(refusal @ Refusal::Signature) => {
            tracing::warn!("Email event refused: {refusal}");
            web::error(StatusCode::BAD_REQUEST, "invalid signature")
        }
        Err(refusal @ Refusal::Unreadable(_)) => {
            tracing::error!("Email event refused: {refusal}");
            web::error(StatusCode::BAD_REQUEST, "unreadable event")
        }
        Err(refusal @ Refusal::NotSaved(_)) => {
            tracing::error!("Email event will be sent again: {refusal}");
            web::error(StatusCode::INTERNAL_SERVER_ERROR, "try again")
        }
    }
}

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::Utc;
use serde::Serialize;

use super::events::Refusal;
use super::{Error, EventReceiver, Service};
use crate::web::{self, CurrentUser};

const SIGNATURE_HEADER: &str = "stripe-signature";
const MAX_EVENT_BYTES: usize = 512 << 10;

#[derive(Serialize)]
struct Link {
    url: String,
}

pub async fn status(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    respond(service.status(host_id).await)
}

pub async fn sign_up(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    respond(service.sign_up(host_id).await.map(|url| Link { url }))
}

fn respond<T: Serialize>(outcome: Result<T, Error>) -> Response {
    let error = match outcome {
        Ok(body) => return web::json(StatusCode::OK, &body),
        Err(error) => error,
    };
    let (status, code) = match &error {
        Error::Off => (StatusCode::FORBIDDEN, "payments_off"),
        Error::EmailNeeded => (StatusCode::UNPROCESSABLE_ENTITY, "email_needed"),
        Error::AlreadyStarting => (StatusCode::CONFLICT, "already_starting"),
        _ => {
            tracing::error!(%error, "Host payment sign-up failed");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not reach Stripe, try again",
            );
        }
    };
    web::error_with_code(status, &error.to_string(), code)
}

pub async fn webhook(
    State(receiver): State<Arc<EventReceiver>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let signature = headers
        .get(SIGNATURE_HEADER)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let Some(body) = web::read_body(body, MAX_EVENT_BYTES).await else {
        return web::error(StatusCode::PAYLOAD_TOO_LARGE, "the event is too large");
    };
    let refusal = match receiver.receive(signature, &body, Utc::now()).await {
        Ok(()) => return web::json(StatusCode::OK, &serde_json::json!({ "received": true })),
        Err(refusal) => refusal,
    };
    match refusal {
        Refusal::Signature => {
            tracing::warn!("Stripe event refused: {refusal}");
            web::error(StatusCode::BAD_REQUEST, "invalid signature")
        }
        Refusal::Unreadable(_) => {
            tracing::error!("Stripe event refused: {refusal}");
            web::error(StatusCode::BAD_REQUEST, "unreadable event")
        }
        Refusal::NotSaved(_) | Refusal::NotHandled { .. } => {
            tracing::error!("Stripe event will be sent again: {refusal}");
            web::error(StatusCode::INTERNAL_SERVER_ERROR, "try again")
        }
    }
}

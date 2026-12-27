use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Error, Service};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 4 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FinishSetupRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    setup_intent_id: String,
    make_default: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ListingCardRequest {
    card_id: Option<Uuid>,
}

pub async fn summary(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    respond(service.summary(host_id).await)
}

pub async fn start_setup(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    respond(service.start_card_setup(host_id).await)
}

pub async fn finish_setup(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    body: Body,
) -> Response {
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<FinishSetupRequest>(&bytes))
        .filter(|request| !request.setup_intent_id.is_empty());
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "setup_intent_id is required");
    };
    respond(
        service
            .finish_card_setup(
                host_id,
                &request.setup_intent_id,
                request.make_default.unwrap_or(true),
            )
            .await,
    )
}

pub async fn make_default(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(card_id): Path<String>,
) -> Response {
    let Ok(card_id) = Uuid::parse_str(&card_id) else {
        return respond::<()>(Err(Error::CardNotFound));
    };
    respond(service.make_default(host_id, card_id).await)
}

pub async fn remove_card(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(card_id): Path<String>,
) -> Response {
    let Ok(card_id) = Uuid::parse_str(&card_id) else {
        return respond::<()>(Err(Error::CardNotFound));
    };
    respond(service.remove_card(host_id, card_id).await)
}

pub async fn choose_listing_card(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return respond::<()>(Err(Error::ListingNotFound));
    };
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<ListingCardRequest>(&bytes));
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "card_id must be a card or null");
    };
    respond(
        service
            .choose_listing_card(host_id, listing_id, request.card_id)
            .await,
    )
}

fn respond<T: Serialize>(outcome: Result<T, Error>) -> Response {
    match outcome {
        Ok(body) => web::json(StatusCode::OK, &body),
        Err(error @ Error::SetupNotComplete) => {
            web::error(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string())
        }
        Err(error @ Error::SetupMismatch) => web::error(StatusCode::FORBIDDEN, &error.to_string()),
        Err(error @ (Error::CardNotFound | Error::ListingNotFound)) => {
            web::error(StatusCode::NOT_FOUND, &error.to_string())
        }
        Err(error @ Error::DefaultCard) => {
            web::error_with_code(StatusCode::CONFLICT, &error.to_string(), "default_card")
        }
        Err(error) => {
            tracing::error!(error = %error, "Host billing request failed");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not process your card, try again",
            )
        }
    }
}

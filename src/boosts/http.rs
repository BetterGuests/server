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
struct PurchaseRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    tier: String,
    #[serde(deserialize_with = "web::null_as_default")]
    auto_renew: bool,
}

pub async fn overview(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    respond(service.overview(host_id).await)
}

pub async fn purchase(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return listing_not_found();
    };
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<PurchaseRequest>(&bytes));
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "tier is required");
    };
    respond(
        service
            .purchase(host_id, listing_id, &request.tier, request.auto_renew)
            .await,
    )
}

pub async fn stop_renewing(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return listing_not_found();
    };
    respond(service.stop_renewing(host_id, listing_id).await)
}

pub async fn resume_renewing(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return listing_not_found();
    };
    respond(service.resume_renewing(host_id, listing_id).await)
}

fn listing_not_found() -> Response {
    web::error(StatusCode::NOT_FOUND, &Error::ListingMissing.to_string())
}

fn respond<T: Serialize>(outcome: Result<T, Error>) -> Response {
    let error = match outcome {
        Ok(body) => return web::json(StatusCode::OK, &body),
        Err(error) => error,
    };
    let status = match error {
        Error::UnknownTier => StatusCode::BAD_REQUEST,
        Error::ListingMissing | Error::NoBoost => StatusCode::NOT_FOUND,
        Error::NotOwner | Error::NotPublished | Error::NoCard | Error::OnHold => {
            StatusCode::FORBIDDEN
        }
        Error::AlreadyBoosted => StatusCode::CONFLICT,
        _ => {
            tracing::error!(error = %error, "Boost request failed");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not process the boost, try again",
            );
        }
    };
    web::error(status, &error.to_string())
}

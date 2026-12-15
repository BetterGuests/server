use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use uuid::Uuid;

use super::{AirbnbPrice, Error, Service};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 4 << 10;

fn refuse(error: &Error) -> Response {
    let status = match error {
        Error::ListingNotFound => StatusCode::NOT_FOUND,
        Error::InvalidUrl | Error::InvalidAmount | Error::InvalidGuestFee => {
            StatusCode::BAD_REQUEST
        }
        Error::Database(..) => {
            tracing::error!(%error, "airbnb price request");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not save the Airbnb details, try again",
            );
        }
    };
    web::error(status, &error.to_string())
}

fn listing(value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| refuse(&Error::ListingNotFound))
}

fn found(price: Option<AirbnbPrice>) -> Response {
    web::json(StatusCode::OK, &serde_json::json!({ "airbnb": price }))
}

pub async fn get(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match service.find(host_id, listing_id).await {
        Ok(price) => found(price),
        Err(error) => refuse(&error),
    }
}

pub async fn put(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<AirbnbPrice>(&bytes));
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    match service.save(host_id, listing_id, &request).await {
        Ok(price) => found(Some(price)),
        Err(error) => refuse(&error),
    }
}

pub async fn remove(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match service.remove(host_id, listing_id).await {
        Ok(()) => found(None),
        Err(error) => refuse(&error),
    }
}

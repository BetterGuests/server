use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use super::{ArrivalDetails, Error, GuideInput, Schedule, StayService, View};
use crate::web::{self, CurrentUser};

const MAX_GUIDE_BODY_BYTES: usize = 32 << 10;
const STAY_NOT_FOUND: &str = "stay not found";
const LISTING_NOT_FOUND: &str = "listing not found";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GuideRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    check_in_time: String,
    #[serde(deserialize_with = "web::null_as_default")]
    check_out_time: String,
    #[serde(deserialize_with = "web::null_as_default")]
    time_zone: String,
    #[serde(deserialize_with = "web::null_as_default")]
    entry_instructions: String,
    #[serde(deserialize_with = "web::null_as_default")]
    entry_code: String,
    #[serde(deserialize_with = "web::null_as_default")]
    wifi_name: String,
    #[serde(deserialize_with = "web::null_as_default")]
    wifi_password: String,
    #[serde(deserialize_with = "web::null_as_default")]
    checkout_instructions: String,
}

impl From<GuideRequest> for GuideInput {
    fn from(request: GuideRequest) -> Self {
        GuideInput {
            schedule: Schedule {
                check_in_time: request.check_in_time,
                check_out_time: request.check_out_time,
                time_zone: request.time_zone,
            },
            details: ArrivalDetails {
                entry_instructions: request.entry_instructions,
                entry_code: request.entry_code,
                wifi_name: request.wifi_name,
                wifi_password: request.wifi_password,
                checkout_instructions: request.checkout_instructions,
            },
        }
    }
}

fn identify(path_value: &str, missing: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(path_value).map_err(|_| web::error(StatusCode::NOT_FOUND, missing))
}

fn stay_error(error: Error) -> Response {
    let status = match error {
        Error::StayNotFound | Error::ListingNotFound => StatusCode::NOT_FOUND,
        Error::InvalidGuide(_) => StatusCode::BAD_REQUEST,
        Error::GuestOnly => StatusCode::FORBIDDEN,
        Error::CheckInClosed | Error::CheckOutClosed | Error::ScheduleLocked => {
            StatusCode::CONFLICT
        }
        _ => {
            tracing::error!(%error, "Stay request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

fn view_response(view: Result<View, Error>) -> Response {
    match view {
        Ok(view) => web::json(StatusCode::OK, &view),
        Err(error) => stay_error(error),
    }
}

pub async fn get_stay(
    State(service): State<Arc<StayService>>,
    CurrentUser(actor_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    match identify(&booking_id, STAY_NOT_FOUND) {
        Ok(booking_id) => view_response(service.stay(actor_id, booking_id).await),
        Err(response) => response,
    }
}

pub async fn check_in(
    State(service): State<Arc<StayService>>,
    CurrentUser(actor_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    match identify(&booking_id, STAY_NOT_FOUND) {
        Ok(booking_id) => view_response(service.check_in(actor_id, booking_id).await),
        Err(response) => response,
    }
}

pub async fn check_out(
    State(service): State<Arc<StayService>>,
    CurrentUser(actor_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    match identify(&booking_id, STAY_NOT_FOUND) {
        Ok(booking_id) => view_response(service.check_out(actor_id, booking_id).await),
        Err(response) => response,
    }
}

pub async fn get_guide(
    State(service): State<Arc<StayService>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let listing_id = match identify(&listing_id, LISTING_NOT_FOUND) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match service.guide(host_id, listing_id).await {
        Ok(guide) => web::json(StatusCode::OK, &guide),
        Err(error) => stay_error(error),
    }
}

pub async fn save_guide(
    State(service): State<Arc<StayService>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let listing_id = match identify(&listing_id, LISTING_NOT_FOUND) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    let invalid = || web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    let Some(bytes) = web::read_body(body, MAX_GUIDE_BODY_BYTES).await else {
        return invalid();
    };
    let Some((request, rest)) = web::decode_first::<GuideRequest>(&bytes) else {
        return invalid();
    };
    if !rest.is_empty() {
        return web::error(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        );
    }
    match service
        .save_guide(host_id, listing_id, request.into())
        .await
    {
        Ok(guide) => web::json(StatusCode::OK, &guide),
        Err(error) => stay_error(error),
    }
}

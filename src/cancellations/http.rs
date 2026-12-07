use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    AdminListing, BookingEvent, CancellationService, Decision, Error, ListingEvent, PopularListing,
    ReportStatus, STATUS_CANCELLED, TeamReport,
};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 32 << 10;

type Service = State<Arc<CancellationService>>;

#[derive(Serialize)]
struct Listings<T> {
    listings: Vec<T>,
}

#[derive(Serialize)]
struct Reports {
    reports: Vec<TeamReport>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PauseRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ProblemRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    details: String,
}

pub async fn admin_listings(
    State(service): Service,
    CurrentUser(admin_id): CurrentUser,
) -> Response {
    respond(
        service
            .admin_listings(admin_id)
            .await
            .map(|listings| Listings::<AdminListing> { listings }),
    )
}

pub async fn popular_listings(
    State(service): Service,
    CurrentUser(admin_id): CurrentUser,
    RawQuery(query): RawQuery,
) -> Response {
    let cities = query_values(query.as_deref(), "city");
    respond(
        service
            .popular_listings(admin_id, &cities)
            .await
            .map(|listings| Listings::<PopularListing> { listings }),
    )
}

pub async fn pause_listing(
    State(service): Service,
    CurrentUser(admin_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(refusal) => return refusal,
    };
    let request: PauseRequest = match request_body(body).await {
        Ok(request) => request,
        Err(refusal) => return refusal,
    };
    respond(
        service
            .pause_listing(admin_id, listing_id, &request.reason)
            .await
            .map(|()| ListingEvent {
                listing_id,
                paused: true,
            }),
    )
}

pub async fn unpause_listing(
    State(service): Service,
    CurrentUser(admin_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(refusal) => return refusal,
    };
    respond(
        service
            .unpause_listing(admin_id, listing_id)
            .await
            .map(|()| ListingEvent {
                listing_id,
                paused: false,
            }),
    )
}

pub async fn get_cancellation(
    State(service): Service,
    CurrentUser(actor_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    match booking(&booking_id) {
        Ok(booking_id) => respond(service.options(actor_id, booking_id).await),
        Err(refusal) => refusal,
    }
}

pub async fn cancel_stay(
    State(service): Service,
    CurrentUser(actor_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    match booking(&booking_id) {
        Ok(booking_id) => respond(service.cancel(actor_id, booking_id).await),
        Err(refusal) => refusal,
    }
}

pub async fn report_problem(
    State(service): Service,
    CurrentUser(guest_id): CurrentUser,
    Path(booking_id): Path<String>,
    body: Body,
) -> Response {
    let booking_id = match booking(&booking_id) {
        Ok(booking_id) => booking_id,
        Err(refusal) => return refusal,
    };
    let request: ProblemRequest = match request_body(body).await {
        Ok(request) => request,
        Err(refusal) => return refusal,
    };
    respond(service.report(guest_id, booking_id, &request.details).await)
}

pub async fn list_stay_reports(
    State(service): Service,
    CurrentUser(admin_id): CurrentUser,
    RawQuery(query): RawQuery,
) -> Response {
    let asked = query_values(query.as_deref(), "status")
        .into_iter()
        .next()
        .unwrap_or_default();
    let status = if asked.is_empty() {
        Some(ReportStatus::Open)
    } else {
        ReportStatus::parse(&asked)
    };
    let Some(status) = status else {
        return web::error(StatusCode::BAD_REQUEST, "status must be open or resolved");
    };
    respond(
        service
            .reports(admin_id, status)
            .await
            .map(|reports| Reports { reports }),
    )
}

pub async fn team_cancel(
    State(service): Service,
    CurrentUser(admin_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    let booking_id = match booking(&booking_id) {
        Ok(booking_id) => booking_id,
        Err(refusal) => return refusal,
    };
    respond(
        service
            .team_cancel(admin_id, booking_id)
            .await
            .map(|()| BookingEvent {
                booking_id,
                status: STATUS_CANCELLED.to_owned(),
            }),
    )
}

pub async fn resolve_stay_report(
    State(service): Service,
    CurrentUser(admin_id): CurrentUser,
    Path(booking_id): Path<String>,
    body: Body,
) -> Response {
    let booking_id = match booking(&booking_id) {
        Ok(booking_id) => booking_id,
        Err(refusal) => return refusal,
    };
    let decision: Decision = match request_body(body).await {
        Ok(decision) => decision,
        Err(refusal) => return refusal,
    };
    respond(service.resolve(admin_id, booking_id, decision).await)
}

fn listing(path_value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(path_value).map_err(|_| refusal(&Error::ListingNotFound))
}

fn booking(path_value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(path_value).map_err(|_| refusal(&Error::BookingNotFound))
}

async fn request_body<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    let invalid = || web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    let bytes = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .ok_or_else(invalid)?;
    let (request, rest) = web::decode_first(&bytes).ok_or_else(invalid)?;
    if !rest.is_empty() {
        return Err(web::error(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ));
    }
    Ok(request)
}

fn unescape(text: &str) -> Option<String> {
    let mut decoded = Vec::with_capacity(text.len());
    let mut bytes = text.bytes();
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => decoded.push(b' '),
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                decoded.push(u8::try_from(high * 16 + low).ok()?);
            }
            other => decoded.push(other),
        }
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

pub(super) fn query_values(query: Option<&str>, name: &str) -> Vec<String> {
    query
        .unwrap_or_default()
        .split('&')
        .filter(|pair| !pair.is_empty() && !pair.contains(';'))
        .filter_map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((unescape(key)?, unescape(value)?))
        })
        .filter(|(key, _)| key == name)
        .map(|(_, value)| value)
        .collect()
}

fn refusal(error: &Error) -> Response {
    let status = match error {
        Error::BookingNotFound | Error::NotAdmin | Error::ListingNotFound => StatusCode::NOT_FOUND,
        Error::InvalidReport(_) | Error::InvalidReason => StatusCode::BAD_REQUEST,
        Error::NotCancellable
        | Error::ReportClosed
        | Error::AlreadyReported
        | Error::AlreadyDecided
        | Error::AlreadyPaused
        | Error::NotPaused
        | Error::StayUnderway
        | Error::HostBanned => StatusCode::CONFLICT,
        Error::PartyToReport => StatusCode::FORBIDDEN,
        Error::Stay(_)
        | Error::Database(..)
        | Error::Transaction(_)
        | Error::TimedOut
        | Error::Expiry(_) => {
            tracing::error!(%error, "Cancellation request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

fn respond<T: Serialize>(outcome: Result<T, Error>) -> Response {
    match outcome {
        Ok(body) => web::json(StatusCode::OK, &body),
        Err(error) => refusal(&error),
    }
}

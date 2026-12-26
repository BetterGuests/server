use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use super::{Error, ListingLink, Service};
use crate::direct_checkout::{self, MAX_GUESTS_OF_ONE_KIND};
use crate::third_party_integrations::pms::Guests;
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 8 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct LinkRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    url: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct GuestsRequest {
    adults: Option<i64>,
    #[serde(deserialize_with = "web::null_as_default")]
    children: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    infants: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pets: i64,
}

fn refuse(error: Error) -> Response {
    let status = match &error {
        Error::ListingNotFound | Error::BookingNotFound | Error::NoLink => StatusCode::NOT_FOUND,
        Error::InvalidLink => StatusCode::BAD_REQUEST,
        Error::NotConfirmed => StatusCode::CONFLICT,
        Error::Checkout(_) | Error::Database(..) | Error::Other(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    match error {
        Error::Checkout(refusal) => direct_checkout::failed(refusal),
        Error::Database(..) | Error::Other(_) => {
            tracing::error!(%error, "payment link request");
            web::error(status, "could not load the payment link, try again")
        }
        other => web::error(status, &other.to_string()),
    }
}

fn answer(outcome: Result<ListingLink, Error>) -> Response {
    match outcome {
        Ok(link) => web::json(StatusCode::OK, &link),
        Err(error) => refuse(error),
    }
}

fn invalid_json() -> Response {
    web::error(StatusCode::BAD_REQUEST, "invalid JSON request")
}

pub async fn get(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return refuse(Error::ListingNotFound);
    };
    answer(service.find(host_id, listing_id).await)
}

pub async fn put(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return refuse(Error::ListingNotFound);
    };
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<LinkRequest>(&bytes));
    let Some(request) = request else {
        return invalid_json();
    };
    answer(service.save(host_id, listing_id, &request.url).await)
}

pub async fn remove(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return refuse(Error::ListingNotFound);
    };
    answer(service.remove(host_id, listing_id).await)
}

pub async fn for_booking(
    State(service): State<Arc<Service>>,
    CurrentUser(guest_id): CurrentUser,
    Path(booking_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(booking_id) = Uuid::parse_str(&booking_id) else {
        return refuse(Error::BookingNotFound);
    };
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<GuestsRequest>(&bytes));
    let Some(request) = request else {
        return invalid_json();
    };
    let guests = request.adults.map(|adults| Guests {
        adults,
        children: request.children,
        infants: request.infants,
        pets: request.pets,
    });
    let countable = |count: i64| (0..=MAX_GUESTS_OF_ONE_KIND).contains(&count);
    if guests.is_some_and(|party| {
        party.adults < 1
            || ![party.adults, party.children, party.infants, party.pets]
                .into_iter()
                .all(countable)
    }) {
        return web::error(StatusCode::BAD_REQUEST, "check the number of guests");
    }
    match service.for_booking(guest_id, booking_id, guests).await {
        Ok(link) => web::json(StatusCode::OK, &link),
        Err(error) => refuse(error),
    }
}

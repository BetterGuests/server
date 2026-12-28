use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use super::{BookingLinks, Error, HostRules, Purpose, Quotes, Stay};
use crate::bookings;
use crate::listings::parse_date;
use crate::third_party_integrations::pms::Guests;
use crate::web::{self, MaybeUser};

const MAX_REQUEST_BYTES: usize = 4096;
const PROVIDER_FAILED: &str = "we could not get the price, try again";
const NOT_PRICED: &str = "could not get the price";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct QuoteRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    starts_on: String,
    #[serde(deserialize_with = "web::null_as_default")]
    ends_on: String,
    #[serde(deserialize_with = "web::null_as_default")]
    adults: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    children: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    infants: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pets: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    reserve: bool,
}

fn bad_request(message: &str) -> Response {
    web::error(StatusCode::BAD_REQUEST, message)
}

fn refuses_the_guest(refusal: &bookings::Error) -> bool {
    matches!(
        refusal,
        bookings::Error::StepsRequired(_)
            | bookings::Error::VerificationRequired
            | bookings::Error::BookingRefused
            | bookings::Error::InvalidBooking(_)
    )
}

fn cannot_be_booked(error: &Error, code: &str) -> Response {
    web::error_with_code(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string(), code)
}

pub(super) fn failed(error: Error) -> Response {
    let error = match error {
        Error::Screening(refusal) if refuses_the_guest(&refusal) => {
            return bookings::create_failure(refusal);
        }
        other => other,
    };
    let status = match &error {
        Error::InvalidStay(_) => StatusCode::BAD_REQUEST,
        Error::ListingNotFound => StatusCode::NOT_FOUND,
        Error::DatesUnavailable => StatusCode::CONFLICT,
        Error::AgainstRule(rule) => {
            return web::error_with_code(
                StatusCode::UNPROCESSABLE_ENTITY,
                &error.to_string(),
                rule.code(),
            );
        }
        Error::OwnListing => return cannot_be_booked(&error, "own_place"),
        Error::ListingPaused => return cannot_be_booked(&error, "listing_paused"),
        Error::CalendarNotConnected => return cannot_be_booked(&error, "calendar_not_connected"),
        Error::BookingLinkMissing | Error::DirectBookingUnavailable(_) => {
            return cannot_be_booked(&error, "host_checkout_off");
        }
        Error::ProviderBusy => StatusCode::SERVICE_UNAVAILABLE,
        Error::ProviderFailed(_) => {
            tracing::warn!(%error, "Checkout quote");
            return web::error(StatusCode::BAD_GATEWAY, PROVIDER_FAILED);
        }
        Error::TimeZone(_) | Error::Database(..) | Error::Other(_) | Error::Screening(_) => {
            tracing::error!(%error, "Checkout quote");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, NOT_PRICED);
        }
    };
    web::error(status, &error.to_string())
}

struct Asked {
    guest_id: Uuid,
    stay: Stay,
    purpose: Purpose,
}

async fn asked(user: Option<Uuid>, listing_id: &str, body: Body) -> Result<Asked, Response> {
    let Some(guest_id) = user else {
        return Err(web::error(
            StatusCode::UNAUTHORIZED,
            web::AUTHENTICATION_REQUIRED,
        ));
    };
    let Ok(listing_id) = Uuid::parse_str(listing_id) else {
        return Err(failed(Error::ListingNotFound));
    };
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<QuoteRequest>(&bytes));
    let Some(request) = request else {
        return Err(bad_request("invalid JSON request"));
    };
    let Some(starts_on) = parse_date(&request.starts_on) else {
        return Err(bad_request("starts_on must be a YYYY-MM-DD date"));
    };
    let Some(ends_on) = parse_date(&request.ends_on) else {
        return Err(bad_request("ends_on must be a YYYY-MM-DD date"));
    };
    let stay = Stay {
        listing_id,
        starts_on,
        ends_on,
        guests: Guests {
            adults: request.adults,
            children: request.children,
            infants: request.infants,
            pets: request.pets,
        },
    };
    let purpose = if request.reserve {
        Purpose::Reserve
    } else {
        Purpose::PriceView
    };
    Ok(Asked {
        guest_id,
        stay,
        purpose,
    })
}

pub async fn checkout_quote(
    State(quotes): State<Arc<dyn Quotes>>,
    MaybeUser(user): MaybeUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let asked = match asked(user, &listing_id, body).await {
        Ok(asked) => asked,
        Err(response) => return response,
    };
    match quotes
        .quote(asked.guest_id, asked.stay, asked.purpose)
        .await
    {
        Ok(quote) => web::json(StatusCode::OK, &quote),
        Err(error) => failed(error),
    }
}

pub async fn open_booking_link(
    State(links): State<Arc<dyn BookingLinks>>,
    MaybeUser(user): MaybeUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let asked = match asked(user, &listing_id, body).await {
        Ok(asked) => asked,
        Err(response) => return response,
    };
    match links.open(asked.guest_id, asked.stay).await {
        Ok(page) => web::json(StatusCode::OK, &page),
        Err(error) => failed(error),
    }
}

pub async fn stay_rules(
    State(rules): State<Arc<dyn HostRules>>,
    Path(listing_id): Path<String>,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return failed(Error::ListingNotFound);
    };
    match rules.rules(listing_id).await {
        Ok(rules) => web::json(StatusCode::OK, &rules),
        Err(error) => failed(error),
    }
}

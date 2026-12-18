use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Change, Dates, Error, Manager};
use crate::web::{self, MaybeUser};

const MAX_REQUEST_BYTES: usize = 8 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RatesRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    from: String,
    #[serde(deserialize_with = "web::null_as_default")]
    to: String,
    price_cents: Option<i64>,
    minimum_nights: Option<i64>,
}

fn write<T: Serialize>(status: StatusCode, body: &T) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(body),
    )
        .into_response()
}

fn message(status: StatusCode, message: &str) -> Response {
    write(status, &serde_json::json!({ "error": message }))
}

fn failed(error: Error) -> Response {
    let status = match error {
        Error::ListingNotFound => StatusCode::NOT_FOUND,
        Error::NotListingOwner => StatusCode::FORBIDDEN,
        Error::Unpriced | Error::Synced => StatusCode::CONFLICT,
        Error::InvalidDates
        | Error::PastDates
        | Error::RangeTooLong
        | Error::InvalidPrice
        | Error::InvalidMinimum => StatusCode::BAD_REQUEST,
        _ => {
            tracing::error!(%error, "Pricing request failed");
            return message(StatusCode::INTERNAL_SERVER_ERROR, "could not load prices");
        }
    };
    message(status, &error.to_string())
}

fn respond<T: Serialize>(result: Result<T, Error>) -> Response {
    match result {
        Ok(body) => write(StatusCode::OK, &body),
        Err(error) => failed(error),
    }
}

fn parse_date(value: &str) -> Option<NaiveDate> {
    let bytes = value.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    NaiveDate::from_ymd_opt(
        value[..4].parse().ok()?,
        value[5..7].parse().ok()?,
        value[8..].parse().ok()?,
    )
}

pub(super) fn parse_dates(from: &str, to: &str) -> Result<Dates, Error> {
    match (parse_date(from), parse_date(to)) {
        (Some(from), Some(to)) => Ok(Dates { from, to }),
        _ => Err(Error::InvalidDates),
    }
}

fn query_dates(query: Option<&str>, from: &str, to: &str) -> Result<Dates, Error> {
    let query = query.unwrap_or_default();
    let first = |name: &str| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .unwrap_or_default()
    };
    parse_dates(&first(from), &first(to))
}

fn host_and_listing(host_id: Option<Uuid>, listing_id: &str) -> Result<(Uuid, Uuid), Response> {
    let Some(host_id) = host_id else {
        return Err(message(
            StatusCode::UNAUTHORIZED,
            web::AUTHENTICATION_REQUIRED,
        ));
    };
    match Uuid::parse_str(listing_id) {
        Ok(listing_id) => Ok((host_id, listing_id)),
        Err(_) => Err(failed(Error::ListingNotFound)),
    }
}

pub async fn quote(
    State(manager): State<Arc<dyn Manager>>,
    MaybeUser(guest_id): MaybeUser,
    Path(listing_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return failed(Error::ListingNotFound);
    };
    let stay = match query_dates(query.as_deref(), "starts_on", "ends_on") {
        Ok(stay) => stay,
        Err(error) => return failed(error),
    };
    match guest_id {
        Some(guest_id) => respond(manager.quote_for_guest(guest_id, listing_id, stay).await),
        None => respond(manager.quote(listing_id, stay).await),
    }
}

pub async fn rates(
    State(manager): State<Arc<dyn Manager>>,
    MaybeUser(host_id): MaybeUser,
    Path(listing_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let (host_id, listing_id) = match host_and_listing(host_id, &listing_id) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    match query_dates(query.as_deref(), "from", "to") {
        Ok(dates) => respond(manager.rates(host_id, listing_id, dates).await),
        Err(error) => failed(error),
    }
}

pub async fn set_rates(
    State(manager): State<Arc<dyn Manager>>,
    MaybeUser(host_id): MaybeUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let (host_id, listing_id) = match host_and_listing(host_id, &listing_id) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<RatesRequest>(&bytes));
    let Some(request) = request else {
        return message(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    let dates = match parse_dates(&request.from, &request.to) {
        Ok(dates) => dates,
        Err(error) => return failed(error),
    };
    let change = Change {
        dates,
        price_cents: request.price_cents,
        minimum_nights: request.minimum_nights,
    };
    respond(manager.set_rates(host_id, listing_id, change).await)
}

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use chrono::Utc;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{Connection, Error, Payload, RATE_PLAN_ID, ROOM_TYPE_ID, Service, read_changes};
use crate::web::{self, CurrentUser};

const MAX_UPDATE_BYTES: usize = 4 << 20;
const MAX_CHANGES: usize = 5000;
const KEY_HEADER: &str = "api-key";

fn refuse_host(error: &Error) -> Response {
    let status = match error {
        Error::ListingNotFound | Error::UnknownCode => StatusCode::NOT_FOUND,
        Error::NotConnected | Error::StillConnected => StatusCode::CONFLICT,
        Error::Database(..) => {
            tracing::error!(%error, "channex connection request");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not update this connection, try again",
            );
        }
    };
    web::error(status, &error.to_string())
}

fn listing(value: &str) -> Result<Uuid, Error> {
    Uuid::parse_str(value).map_err(|_| Error::ListingNotFound)
}

fn respond(result: Result<Connection, Error>) -> Response {
    match result {
        Ok(connection) => web::json(StatusCode::OK, &json!({ "connection": connection })),
        Err(error) => refuse_host(&error),
    }
}

pub async fn connections(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    match service.store.connections(host_id).await {
        Ok(connections) => web::json(StatusCode::OK, &json!({ "connections": connections })),
        Err(error) => refuse_host(&error),
    }
}

pub async fn connect(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let connected = async { service.connect(host_id, listing(&listing_id)?).await };
    respond(connected.await)
}

pub async fn disconnect(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let disconnected = async {
        let listing_id = listing(&listing_id)?;
        service.store.disconnect(host_id, listing_id).await?;
        service.connection(host_id, listing_id).await
    };
    respond(disconnected.await)
}

pub async fn release(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    let released = async { service.store.release(host_id, listing(&listing_id)?).await };
    match released.await {
        Ok(()) => web::no_content(),
        Err(error) => refuse_host(&error),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct HotelQuery {
    hotel_code: String,
}

fn refuse_channex(status: StatusCode, message: &str) -> Response {
    web::json(status, &json!({ "success": false, "error": message }))
}

fn failed(error: &Error) -> Response {
    if let Error::Database(..) = error {
        tracing::error!(%error, "channex update");
        return refuse_channex(StatusCode::INTERNAL_SERVER_ERROR, "internal error");
    }
    refuse_channex(StatusCode::NOT_FOUND, &Error::UnknownCode.to_string())
}

fn is_channex(service: &Service, headers: &HeaderMap) -> bool {
    headers
        .get(KEY_HEADER)
        .is_some_and(|key| service.accepts(key.as_bytes()))
}

fn wrong_key() -> Response {
    refuse_channex(StatusCode::FORBIDDEN, "wrong api-key")
}

pub async fn test_connection(
    State(service): State<Arc<Service>>,
    headers: HeaderMap,
    Query(query): Query<HotelQuery>,
) -> Response {
    if !is_channex(&service, &headers) {
        return wrong_key();
    }
    match service.store.place(&query.hotel_code, true).await {
        Ok(_) => web::json(StatusCode::OK, &json!({ "success": true })),
        Err(error) => failed(&error),
    }
}

pub async fn mapping_details(
    State(service): State<Arc<Service>>,
    headers: HeaderMap,
    Query(query): Query<HotelQuery>,
) -> Response {
    if !is_channex(&service, &headers) {
        return wrong_key();
    }
    let place = match service.store.place(&query.hotel_code, false).await {
        Ok(place) => place,
        Err(error) => return failed(&error),
    };
    web::json(
        StatusCode::OK,
        &json!({ "data": {
            "type": "mapping_details",
            "attributes": { "room_types": [{
                "id": ROOM_TYPE_ID,
                "title": place.title,
                "rate_plans": [{
                    "id": RATE_PLAN_ID,
                    "title": "Nightly rate",
                    "sell_mode": "per_room",
                    "max_persons": place.max_guests,
                    "currency": "USD",
                    "read_only": false,
                }],
            }] },
        } }),
    )
}

pub async fn changes(
    State(service): State<Arc<Service>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if !is_channex(&service, &headers) {
        return wrong_key();
    }
    let payload = web::read_body(body, MAX_UPDATE_BYTES)
        .await
        .and_then(|bytes| serde_json::from_slice::<Payload>(&bytes).ok());
    let Some(payload) = payload else {
        return refuse_channex(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    let count: usize = payload
        .data
        .iter()
        .map(|notification| notification.attributes.changes.len())
        .sum();
    if !(1..=MAX_CHANGES).contains(&count) {
        return refuse_channex(
            StatusCode::BAD_REQUEST,
            &format!("send from 1 to {MAX_CHANGES} changes"),
        );
    }
    let receipt = Uuid::new_v4();
    let today = Utc::now().date_naive();
    let mut problem = None;
    for notification in &payload.data {
        let sent = &notification.attributes;
        let place = match service.store.place(&sent.hotel_code, false).await {
            Ok(place) => place,
            Err(error) => return failed(&error),
        };
        let read = read_changes(&sent.changes, place.max_guests, today);
        if let Err(error) = service.store.apply(&sent.hotel_code, &read, today).await {
            return failed(&error);
        }
        tracing::info!(
            %receipt,
            request_id = sent.request_id.as_deref().unwrap_or_default(),
            listing_id = %place.listing_id,
            nights = read.nights.len(),
            problem = read.problem.unwrap_or_default(),
            "Channex update applied"
        );
        problem = problem.or(read.problem);
    }
    match problem {
        None => web::json(
            StatusCode::OK,
            &json!({ "success": true, "unique_id": receipt }),
        ),
        Some(problem) => web::json(
            StatusCode::UNPROCESSABLE_ENTITY,
            &json!({ "success": false, "unique_id": receipt, "error": problem }),
        ),
    }
}

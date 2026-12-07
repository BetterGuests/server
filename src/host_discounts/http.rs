use std::collections::BTreeMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use super::{Error, Manager, Settings, TierChange};
use crate::web::{self, MaybeUser};

const MAX_REQUEST_BYTES: usize = 8 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PutRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    tiers: Vec<Value>,
}

fn tier_changes(values: Vec<Value>) -> Option<Vec<TierChange>> {
    values
        .into_iter()
        .map(|value| match value {
            Value::Null => Some(TierChange::default()),
            Value::Object(_) => serde_json::from_value(value).ok(),
            _ => None,
        })
        .collect()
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

fn unauthenticated() -> Response {
    message(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED)
}

fn failed(error: Error) -> Response {
    if matches!(error, Error::InvalidTiers | Error::InvalidPercent) {
        return message(StatusCode::BAD_REQUEST, &error.to_string());
    }
    tracing::error!(%error, "Host discount request failed");
    message(
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not process discounts, try again",
    )
}

fn respond(settings: Result<Settings, Error>) -> Response {
    match settings {
        Ok(settings) => write(StatusCode::OK, &settings),
        Err(error) => failed(error),
    }
}

pub async fn get(
    State(manager): State<Arc<dyn Manager>>,
    MaybeUser(host_id): MaybeUser,
) -> Response {
    match host_id {
        Some(host_id) => respond(manager.tiers(host_id).await),
        None => unauthenticated(),
    }
}

pub async fn guest_listing_discounts(
    State(manager): State<Arc<dyn Manager>>,
    MaybeUser(guest_id): MaybeUser,
) -> Response {
    let Some(guest_id) = guest_id else {
        return unauthenticated();
    };
    let percents = match manager.listing_percents(guest_id).await {
        Ok(percents) => percents,
        Err(error) => return failed(error),
    };
    let discounts: BTreeMap<Uuid, i64> = percents.into_iter().collect();
    let mut response = write(
        StatusCode::OK,
        &serde_json::json!({ "discounts": discounts }),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub async fn put(
    State(manager): State<Arc<dyn Manager>>,
    MaybeUser(host_id): MaybeUser,
    body: Body,
) -> Response {
    let Some(host_id) = host_id else {
        return unauthenticated();
    };
    let changes = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<PutRequest>(&bytes))
        .and_then(|request| tier_changes(request.tiers));
    match changes {
        Some(changes) => respond(manager.set_tiers(host_id, &changes).await),
        None => message(StatusCode::BAD_REQUEST, "invalid JSON request"),
    }
}

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::json;
use uuid::Uuid;

use super::{ChannelService, Delivery, Error};
use crate::web::{self, MaybeUser};

const MAX_WEBHOOK_BYTES: usize = 1 << 20;
pub const TIMESTAMP_HEADER: &str = "x-hmac-timestamp";
pub const SIGNATURE_HEADER: &str = "x-hmac-signature-256";

pub struct ChannelApi {
    pub service: Arc<ChannelService>,
}

fn refused(error: &Error) -> Response {
    let status = match error {
        Error::ListingNotFound => StatusCode::NOT_FOUND,
        Error::PriceMissing | Error::ManagedElsewhere => StatusCode::UNPROCESSABLE_ENTITY,
        Error::Refused | Error::Invalid(_) | Error::NotFound | Error::Unavailable => {
            tracing::warn!(%error, "channel manager");
            return web::error(
                StatusCode::BAD_GATEWAY,
                "the channel manager did not answer, try again",
            );
        }
        Error::Other(_) => {
            tracing::error!(%error, "channel manager");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not list this place on other sites",
            );
        }
    };
    web::error(status, &error.to_string())
}

pub async fn channel_status(
    State(api): State<Arc<ChannelApi>>,
    MaybeUser(user): MaybeUser,
    Path(listing_id): Path<Uuid>,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    match api.service.connected(host_id, listing_id).await {
        Ok(connected) => web::json(StatusCode::OK, &json!({ "connected": connected })),
        Err(error) => refused(&error),
    }
}

pub async fn connect_listing(
    State(api): State<Arc<ChannelApi>>,
    MaybeUser(user): MaybeUser,
    Path(listing_id): Path<Uuid>,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    match api.service.connect(host_id, listing_id).await {
        Ok(_) => web::json(StatusCode::OK, &json!({ "connected": true })),
        Err(error) => refused(&error),
    }
}

pub async fn webhook(
    State(api): State<Arc<ChannelApi>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(body) = web::read_body(body, MAX_WEBHOOK_BYTES).await else {
        return web::error(StatusCode::PAYLOAD_TOO_LARGE, "too large");
    };
    let read = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_owned()
    };
    let signatures = read(SIGNATURE_HEADER);
    let delivery = api
        .service
        .receive(&read(TIMESTAMP_HEADER), signatures.split(','), &body)
        .await;
    match delivery {
        Delivery::Recorded | Delivery::Ignored => web::no_content(),
        Delivery::Rejected(_) => web::error(StatusCode::UNAUTHORIZED, "invalid signature"),
        Delivery::Unreadable => web::error(StatusCode::BAD_REQUEST, "invalid JSON request"),
        Delivery::Failed => web::error(StatusCode::SERVICE_UNAVAILABLE, "try again"),
    }
}

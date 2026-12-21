use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde_json::json;

use super::service::{Delivery, PaymentsService};
use super::{Application, Error};
use crate::web::{self, MaybeUser};

const MAX_WEBHOOK_BYTES: usize = 256 << 10;
const MAX_APPLICATION_BYTES: usize = 32 << 10;
pub const TIMESTAMP_HEADER: &str = "x-talus-webhook-timestamp";
pub const SIGNATURE_HEADER: &str = "x-talus-webhook-signature";

pub struct TalusApi {
    pub service: PaymentsService,
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

fn refused(error: &Error) -> Response {
    let status = match error {
        Error::ContactMissing => StatusCode::UNPROCESSABLE_ENTITY,
        Error::AlreadyExists | Error::Locked => StatusCode::CONFLICT,
        Error::Invalid(_) => StatusCode::UNPROCESSABLE_ENTITY,
        Error::Refused | Error::Unavailable => StatusCode::BAD_GATEWAY,
        Error::Other(_) => {
            tracing::error!(%error, "host payments");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not set up payments",
            );
        }
    };
    web::error(status, &error.to_string())
}

pub async fn payments_status(
    State(api): State<Arc<TalusApi>>,
    MaybeUser(user): MaybeUser,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    match api.service.status(host_id).await {
        Ok(state) => web::json(StatusCode::OK, &json!({ "state": state })),
        Err(error) => refused(&error),
    }
}

pub async fn start_onboarding(
    State(api): State<Arc<TalusApi>>,
    MaybeUser(user): MaybeUser,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    match api.service.start(host_id).await {
        Ok(url) => web::json(StatusCode::OK, &json!({ "url": url })),
        Err(error) => refused(&error),
    }
}

pub async fn application(State(api): State<Arc<TalusApi>>, MaybeUser(user): MaybeUser) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    match api.service.application(host_id).await {
        Ok((application, on_file)) => web::json(
            StatusCode::OK,
            &json!({ "application": application, "on_file": on_file }),
        ),
        Err(error) => refused(&error),
    }
}

pub async fn save_application(
    State(api): State<Arc<TalusApi>>,
    MaybeUser(user): MaybeUser,
    body: Body,
) -> Response {
    let Some(host_id) = user else {
        return web::error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    let Some(body) = web::read_body(body, MAX_APPLICATION_BYTES).await else {
        return web::error(StatusCode::PAYLOAD_TOO_LARGE, "too large");
    };
    let Some(application) = web::decode::<Application>(&body) else {
        return web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    match api.service.save(host_id, &application).await {
        Ok(state) => web::json(StatusCode::OK, &json!({ "state": state })),
        Err(error) => refused(&error),
    }
}

pub async fn webhook(State(api): State<Arc<TalusApi>>, headers: HeaderMap, body: Body) -> Response {
    let Some(body) = web::read_body(body, MAX_WEBHOOK_BYTES).await else {
        return web::error(StatusCode::PAYLOAD_TOO_LARGE, "too large");
    };
    let delivery = api
        .service
        .receive(
            header(&headers, TIMESTAMP_HEADER),
            header(&headers, SIGNATURE_HEADER),
            &body,
        )
        .await;
    match delivery {
        Delivery::Recorded | Delivery::Ignored => web::no_content(),
        Delivery::Rejected(_) => web::error(StatusCode::UNAUTHORIZED, "invalid signature"),
        Delivery::Unreadable => web::error(StatusCode::BAD_REQUEST, "invalid JSON request"),
        Delivery::Failed => web::error(StatusCode::SERVICE_UNAVAILABLE, "try again"),
    }
}

use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;

use super::{Error, WaitlistService};
use crate::web;

const MAX_BODY_BYTES: usize = 1 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct JoinRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    email: String,
    #[serde(deserialize_with = "web::null_as_default")]
    country: String,
}

pub async fn join(State(service): State<Arc<WaitlistService>>, body: Body) -> Response {
    let request = web::read_body(body, MAX_BODY_BYTES)
        .await
        .and_then(|bytes| web::decode::<JoinRequest>(&bytes));
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    match service.join(&request.email, &request.country).await {
        Ok(()) => web::no_content(),
        Err(error @ (Error::InvalidEmail | Error::InvalidCountry)) => {
            web::error(StatusCode::BAD_REQUEST, &error.to_string())
        }
        Err(error) => {
            tracing::error!(%error, "Waitlist signup");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not complete request",
            )
        }
    }
}

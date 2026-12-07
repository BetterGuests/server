use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use serde::{Deserialize, Serialize};

use super::{Error, Service};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 4 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FinishSetupRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    setup_intent_id: String,
}

pub async fn summary(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    respond(service.summary(host_id).await)
}

pub async fn start_setup(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    respond(service.start_card_setup(host_id).await)
}

pub async fn finish_setup(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    body: Body,
) -> Response {
    let request = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode::<FinishSetupRequest>(&bytes))
        .filter(|request| !request.setup_intent_id.is_empty());
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "setup_intent_id is required");
    };
    respond(
        service
            .finish_card_setup(host_id, &request.setup_intent_id)
            .await,
    )
}

fn respond<T: Serialize>(outcome: Result<T, Error>) -> Response {
    match outcome {
        Ok(body) => web::json(StatusCode::OK, &body),
        Err(error @ Error::SetupNotComplete) => {
            web::error(StatusCode::UNPROCESSABLE_ENTITY, &error.to_string())
        }
        Err(error @ Error::SetupMismatch) => web::error(StatusCode::FORBIDDEN, &error.to_string()),
        Err(error) => {
            tracing::error!(error = %error, "Host billing request failed");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not process your card, try again",
            )
        }
    }
}

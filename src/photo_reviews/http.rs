use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use super::{Error, PhotoReviewService};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BODY_BYTES: usize = 1 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DecisionRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    action: String,
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

pub async fn list_photos(
    State(service): State<Arc<PhotoReviewService>>,
    CurrentUser(admin_id): CurrentUser,
) -> Response {
    match service.waiting(admin_id).await {
        Ok(photos) => web::json(StatusCode::OK, &serde_json::json!({ "photos": photos })),
        Err(error) => fail(&error),
    }
}

pub async fn decide_photo(
    State(service): State<Arc<PhotoReviewService>>,
    CurrentUser(admin_id): CurrentUser,
    Path(photo_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(photo_id) = Uuid::parse_str(&photo_id) else {
        return fail(&Error::NotFound);
    };
    let request: Option<DecisionRequest> = web::read_body(body, MAX_REQUEST_BODY_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes));
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    match service
        .decide(admin_id, photo_id, &request.action, &request.reason)
        .await
    {
        Ok(()) => web::no_content(),
        Err(error) => fail(&error),
    }
}

fn fail(error: &Error) -> Response {
    let status = match error {
        Error::InvalidDecision => StatusCode::BAD_REQUEST,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::CheckAdmin(_) | Error::SignPhoto(_) | Error::Database(..) => {
            tracing::error!(%error, "Listing photo review");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

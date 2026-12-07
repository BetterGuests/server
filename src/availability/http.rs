use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use uuid::Uuid;

use super::{Error, Reader};
use crate::web;

fn write<T: Serialize>(status: StatusCode, body: &T) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(body),
    )
        .into_response()
}

fn failure(status: StatusCode, message: &str) -> Response {
    write(status, &serde_json::json!({ "error": message }))
}

pub async fn list_booked_dates(
    State(reader): State<Arc<dyn Reader>>,
    Path(listing_id): Path<String>,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return failure(StatusCode::BAD_REQUEST, "invalid listing id");
    };
    match reader.booked_ranges(listing_id).await {
        Ok(ranges) => write(StatusCode::OK, &serde_json::json!({ "booked": ranges })),
        Err(Error::ListingNotFound) => failure(StatusCode::NOT_FOUND, "listing not found"),
        Err(error) => {
            tracing::error!(%error, "List booked dates failed");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load booked dates",
            )
        }
    }
}

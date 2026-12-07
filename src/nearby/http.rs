use std::sync::Arc;

use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use uuid::Uuid;

use super::{Error, Place, PlaceSearcher};
use crate::agent_oauth::go_url::QueryValues;
use crate::web;

#[derive(Serialize)]
struct SearchResponse {
    category: String,
    places: Vec<Place>,
}

fn failure(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(&serde_json::json!({ "error": message })),
    )
        .into_response()
}

pub async fn search(
    State(searcher): State<Arc<dyn PlaceSearcher>>,
    Path(listing_id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return failure(StatusCode::BAD_REQUEST, "invalid listing id");
    };
    let category = QueryValues::parse(&query.unwrap_or_default()).get("category");
    match searcher.search(listing_id, &category).await {
        Ok(places) => (
            [
                (header::CONTENT_TYPE, "application/json"),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            web::encode(&SearchResponse { category, places }),
        )
            .into_response(),
        Err(Error::UnknownCategory) => failure(StatusCode::BAD_REQUEST, "unknown category"),
        Err(Error::ListingNotFound) => failure(StatusCode::NOT_FOUND, "listing not found"),
        Err(error @ Error::SourceUnavailable(_)) => {
            tracing::warn!(%error, "nearby places source unavailable");
            failure(
                StatusCode::BAD_GATEWAY,
                "nearby places are unavailable right now",
            )
        }
        Err(error) => {
            tracing::error!(%error, "nearby search failed");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not search nearby places",
            )
        }
    }
}

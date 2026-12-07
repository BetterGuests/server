use std::sync::Arc;

use axum::extract::{RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;

use super::{Destination, DestinationService, Error, GEOCODER_UNAVAILABLE, Suggestion};
use crate::web;

const MAX_QUERY_LENGTH: usize = 120;
const SUGGEST_CACHE: &str = "public, max-age=60";
const RESOLVE_CACHE: &str = "public, max-age=300";

#[derive(Serialize)]
struct SuggestResponse {
    suggestions: Vec<Suggestion>,
}

#[derive(Serialize)]
struct ResolveResponse {
    destination: Destination,
}

fn unescape(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => decoded.push(b' '),
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                decoded.push((high * 16 + low) as u8);
            }
            other => decoded.push(other),
        }
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

fn query_value(query: &str, wanted: &str) -> Option<String> {
    query
        .split('&')
        .filter(|pair| !pair.contains(';'))
        .find_map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let value = unescape(value)?;
            (unescape(name)? == wanted).then_some(value)
        })
}

fn query_text(query: Option<&str>) -> Option<String> {
    let text = query_value(query.unwrap_or_default(), "q").unwrap_or_default();
    let text = text.trim();
    (text.len() <= MAX_QUERY_LENGTH).then(|| text.to_owned())
}

fn reply<T: Serialize>(status: StatusCode, cache_control: &'static str, body: &T) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, cache_control),
        ],
        web::encode(body),
    )
        .into_response()
}

fn too_long() -> Response {
    web::error(StatusCode::BAD_REQUEST, "search is too long")
}

pub async fn suggest(
    State(service): State<Arc<DestinationService>>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(text) = query_text(query.as_deref()) else {
        return too_long();
    };
    match service.suggest(&text).await {
        Ok(suggestions) => reply(
            StatusCode::OK,
            SUGGEST_CACHE,
            &SuggestResponse { suggestions },
        ),
        Err(error) => {
            tracing::error!(%error, "suggest destinations");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load suggestions",
            )
        }
    }
}

pub async fn resolve(
    State(service): State<Arc<DestinationService>>,
    RawQuery(query): RawQuery,
) -> Response {
    let Some(text) = query_text(query.as_deref()) else {
        return too_long();
    };
    match service.resolve(&text).await {
        Ok(destination) => reply(
            StatusCode::OK,
            RESOLVE_CACHE,
            &ResolveResponse { destination },
        ),
        Err(error) => resolve_error(&error),
    }
}

fn resolve_error(error: &Error) -> Response {
    match error {
        Error::EmptyQuery => web::error(StatusCode::BAD_REQUEST, &error.to_string()),
        Error::UnknownDestination => web::error(StatusCode::NOT_FOUND, &error.to_string()),
        Error::GeocoderUnavailable(_) => {
            tracing::warn!(%error, "resolve destination");
            web::error(StatusCode::SERVICE_UNAVAILABLE, GEOCODER_UNAVAILABLE)
        }
        Error::GeocoderBaseUrl(_) | Error::ListingPlaces(_) => {
            tracing::error!(%error, "resolve destination");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not look up that place",
            )
        }
    }
}

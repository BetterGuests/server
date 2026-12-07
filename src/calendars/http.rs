use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::{Error, Manager, Overview};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 8 << 10;
const CALENDAR_FILE: &str = ".ics";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct FeedRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    name: String,
    #[serde(deserialize_with = "web::null_as_default")]
    url: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct BlockRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    starts_on: String,
    #[serde(deserialize_with = "web::null_as_default")]
    ends_on: String,
}

fn refuse(error: &Error) -> Response {
    let status = match error {
        Error::ListingNotFound
        | Error::FeedNotFound
        | Error::CalendarUnknown
        | Error::BlockNotFound => StatusCode::NOT_FOUND,
        Error::InvalidName | Error::InvalidAddress | Error::OwnCalendar | Error::InvalidDates => {
            StatusCode::BAD_REQUEST
        }
        Error::DuplicateFeed | Error::TooManyFeeds | Error::DatesBooked | Error::AlreadyBlocked => {
            StatusCode::CONFLICT
        }
        Error::Unreachable | Error::NotACalendar | Error::TooLarge => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        Error::Database(..) => {
            tracing::error!(%error, "calendar sync request");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load calendar sync",
            );
        }
    };
    web::error(status, &error.to_string())
}

fn respond(outcome: Result<Overview, Error>) -> Response {
    match outcome {
        Ok(overview) => web::json(StatusCode::OK, &overview),
        Err(error) => refuse(&error),
    }
}

fn listing(value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| refuse(&Error::ListingNotFound))
}

fn listing_and_feed(listing_id: &str, feed_id: &str) -> Result<(Uuid, Uuid), Response> {
    let listing_id = listing(listing_id)?;
    let feed_id = Uuid::parse_str(feed_id).map_err(|_| refuse(&Error::FeedNotFound))?;
    Ok((listing_id, feed_id))
}

async fn request<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes))
        .ok_or_else(|| web::error(StatusCode::BAD_REQUEST, "invalid JSON request"))
}

pub async fn export_calendar(
    State(manager): State<Arc<dyn Manager>>,
    Path(file): Path<String>,
) -> Response {
    let Some(token) = file
        .strip_suffix(CALENDAR_FILE)
        .filter(|token| !token.is_empty())
    else {
        return refuse(&Error::CalendarUnknown);
    };
    match manager.export(token).await {
        Ok(calendar) => (
            [
                (header::CONTENT_TYPE, "text/calendar; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"better-guests.ics\"",
                ),
                (header::CACHE_CONTROL, "no-store"),
            ],
            calendar,
        )
            .into_response(),
        Err(error) => refuse(&error),
    }
}

pub async fn calendar_overview(
    State(manager): State<Arc<dyn Manager>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    match listing(&listing_id) {
        Ok(listing_id) => respond(manager.overview(host_id, listing_id).await),
        Err(response) => response,
    }
}

pub async fn add_calendar_feed(
    State(manager): State<Arc<dyn Manager>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match request::<FeedRequest>(body).await {
        Ok(feed) => respond(
            manager
                .add_feed(host_id, listing_id, &feed.name, &feed.url)
                .await,
        ),
        Err(response) => response,
    }
}

pub async fn refresh_calendar_feed(
    State(manager): State<Arc<dyn Manager>>,
    CurrentUser(host_id): CurrentUser,
    Path((listing_id, feed_id)): Path<(String, String)>,
) -> Response {
    match listing_and_feed(&listing_id, &feed_id) {
        Ok((listing_id, feed_id)) => respond(manager.refresh(host_id, listing_id, feed_id).await),
        Err(response) => response,
    }
}

pub async fn remove_calendar_feed(
    State(manager): State<Arc<dyn Manager>>,
    CurrentUser(host_id): CurrentUser,
    Path((listing_id, feed_id)): Path<(String, String)>,
) -> Response {
    match listing_and_feed(&listing_id, &feed_id) {
        Ok((listing_id, feed_id)) => {
            respond(manager.remove_feed(host_id, listing_id, feed_id).await)
        }
        Err(response) => response,
    }
}

pub async fn reset_calendar_link(
    State(manager): State<Arc<dyn Manager>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    match listing(&listing_id) {
        Ok(listing_id) => respond(manager.reset_link(host_id, listing_id).await),
        Err(response) => response,
    }
}

pub async fn block_calendar_dates(
    State(manager): State<Arc<dyn Manager>>,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match request::<BlockRequest>(body).await {
        Ok(dates) => respond(
            manager
                .block(host_id, listing_id, &dates.starts_on, &dates.ends_on)
                .await,
        ),
        Err(response) => response,
    }
}

pub async fn unblock_calendar_dates(
    State(manager): State<Arc<dyn Manager>>,
    CurrentUser(host_id): CurrentUser,
    Path((listing_id, block_id)): Path<(String, String)>,
) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match Uuid::parse_str(&block_id) {
        Ok(block_id) => respond(manager.unblock(host_id, listing_id, block_id).await),
        Err(_) => refuse(&Error::BlockNotFound),
    }
}

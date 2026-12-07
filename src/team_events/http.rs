use std::sync::{Arc, LazyLock};

use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use chrono::{DateTime, Utc};
use regex::Regex;

use super::{Error, TeamEventsService};
use crate::messages::query_values;
use crate::web::{self, CurrentUser};

static RFC3339: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4}-[0-9]{2}-[0-9]{2}T)([0-9]{1,2})(:[0-5][0-9]:[0-5][0-9])(?:[.,]([0-9]+))?(Z|[+\-][0-9]{2}:[0-9]{2})$")
        .expect("timestamp pattern")
});

pub(super) fn timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let parts = RFC3339.captures(raw)?;
    let fraction = parts
        .get(4)
        .map_or(String::new(), |digits| format!(".{:.9}", digits.as_str()));
    let normalized = format!(
        "{}{:0>2}{}{fraction}{}",
        &parts[1], &parts[2], &parts[3], &parts[5]
    );
    DateTime::parse_from_rfc3339(&normalized)
        .ok()
        .map(|parsed| parsed.with_timezone(&Utc))
}

pub async fn team_event_feed(
    State(service): State<Arc<TeamEventsService>>,
    CurrentUser(admin_id): CurrentUser,
    RawQuery(query): RawQuery,
) -> Response {
    let first = |name| {
        query_values(query.as_deref().unwrap_or_default(), name)
            .into_iter()
            .next()
            .filter(|value| !value.is_empty())
    };
    let since = match first("since") {
        Some(raw) => match timestamp(&raw) {
            Some(since) => Some(since),
            None => {
                return web::error(StatusCode::BAD_REQUEST, "since must be an RFC 3339 time");
            }
        },
        None => None,
    };
    let kinds: Vec<String> = first("kind").map_or_else(Vec::new, |raw| {
        raw.split(',').map(|kind| kind.trim().to_owned()).collect()
    });
    match service.feed(admin_id, since, &kinds).await {
        Ok(events) => web::json(StatusCode::OK, &serde_json::json!({ "events": events })),
        Err(Error::NotAdmin) => web::error(StatusCode::NOT_FOUND, "not found"),
        Err(Error::InvalidKind(_)) => web::error(StatusCode::BAD_REQUEST, "unknown event kind"),
        Err(error) => {
            tracing::error!(%error, "read team events");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read events right now",
            )
        }
    }
}

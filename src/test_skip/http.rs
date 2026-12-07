use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use super::{Error, TimeSkipService};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BODY_BYTES: usize = 1 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SkipRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    stage: String,
}

pub async fn time_skip_stages(
    State(service): State<Arc<TimeSkipService>>,
    CurrentUser(member_id): CurrentUser,
    Path(raw_id): Path<String>,
) -> Response {
    let Ok(booking_id) = Uuid::parse_str(&raw_id) else {
        return fail(&Error::NotTestBooking);
    };
    match service.stages(member_id, booking_id).await {
        Ok(stages) => web::json(StatusCode::OK, &serde_json::json!({ "stages": stages })),
        Err(error) => fail(&error),
    }
}

pub async fn skip_time(
    State(service): State<Arc<TimeSkipService>>,
    CurrentUser(member_id): CurrentUser,
    Path(raw_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(booking_id) = Uuid::parse_str(&raw_id) else {
        return fail(&Error::NotTestBooking);
    };
    let request: Option<SkipRequest> = web::read_body(body, MAX_REQUEST_BODY_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes));
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    match service.skip(member_id, booking_id, &request.stage).await {
        Ok(()) => web::no_content(),
        Err(error) => fail(&error),
    }
}

fn fail(error: &Error) -> Response {
    let status = match error {
        Error::NotTestBooking => StatusCode::NOT_FOUND,
        Error::StageUnavailable | Error::DatesTaken => StatusCode::CONFLICT,
        _ => {
            tracing::error!(%error, "Time skip request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

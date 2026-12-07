use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde_json::value::RawValue;
use uuid::Uuid;

use super::{Error, FeedbackService, Submission};
use crate::messages::query_values;
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BODY_BYTES: usize = 3 << 20;

pub async fn send_feedback(
    State(service): State<Arc<FeedbackService>>,
    CurrentUser(sender_id): CurrentUser,
    body: Body,
) -> Response {
    let submission = match decode(body).await {
        Ok(submission) => submission,
        Err(response) => return response,
    };
    match service.send(sender_id, submission).await {
        Ok(receipt) => web::json(
            StatusCode::CREATED,
            &serde_json::json!({ "feedback": receipt }),
        ),
        Err(error) => fail(&error),
    }
}

pub async fn list_feedback(
    State(service): State<Arc<FeedbackService>>,
    CurrentUser(admin_id): CurrentUser,
    RawQuery(query): RawQuery,
) -> Response {
    let status = query_values(query.as_deref().unwrap_or_default(), "status")
        .into_iter()
        .next()
        .unwrap_or_default();
    if !matches!(status.as_str(), "" | "open" | "closed") {
        return web::error(StatusCode::BAD_REQUEST, "status must be open or closed");
    }
    match service.list(admin_id, status != "closed").await {
        Ok(items) => web::json(StatusCode::OK, &serde_json::json!({ "feedback": items })),
        Err(error) => fail(&error),
    }
}

pub async fn feedback_screenshot(
    State(service): State<Arc<FeedbackService>>,
    CurrentUser(admin_id): CurrentUser,
    Path(raw_id): Path<String>,
) -> Response {
    let Ok(feedback_id) = Uuid::parse_str(&raw_id) else {
        return fail(&Error::FeedbackNotFound);
    };
    match service.screenshot(admin_id, feedback_id).await {
        Ok(screenshot) => (
            [
                (header::CONTENT_TYPE, screenshot.content_type),
                (header::CONTENT_LENGTH, screenshot.data.len().to_string()),
                (header::CACHE_CONTROL, "private, no-store".to_owned()),
            ],
            screenshot.data,
        )
            .into_response(),
        Err(error) => fail(&error),
    }
}

pub async fn resolve_feedback(
    State(service): State<Arc<FeedbackService>>,
    CurrentUser(admin_id): CurrentUser,
    Path(raw_id): Path<String>,
) -> Response {
    let Ok(feedback_id) = Uuid::parse_str(&raw_id) else {
        return fail(&Error::FeedbackNotFound);
    };
    match service.resolve(admin_id, feedback_id).await {
        Ok(()) => web::no_content(),
        Err(error) => fail(&error),
    }
}

async fn read_capped(body: Body) -> Option<(Vec<u8>, bool)> {
    let mut stream = body.into_data_stream();
    let mut bytes = Vec::new();
    while let Some(chunk) = stream.next().await {
        bytes.extend_from_slice(&chunk.ok()?);
        if bytes.len() > MAX_REQUEST_BODY_BYTES {
            bytes.truncate(MAX_REQUEST_BODY_BYTES);
            return Some((bytes, true));
        }
    }
    Some((bytes, false))
}

fn invalid_json() -> Response {
    web::error(StatusCode::BAD_REQUEST, "invalid JSON request")
}

async fn decode(body: Body) -> Result<Submission, Response> {
    let (bytes, truncated) = read_capped(body).await.ok_or_else(invalid_json)?;
    let too_large = || {
        web::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            &Error::InvalidScreenshot.to_string(),
        )
    };
    match serde_json::Deserializer::from_slice(&bytes)
        .into_iter::<&RawValue>()
        .next()
    {
        Some(Ok(_)) => {}
        Some(Err(error)) if !(truncated && error.is_eof()) => return Err(invalid_json()),
        _ if truncated => return Err(too_large()),
        _ => return Err(invalid_json()),
    }
    let (submission, rest) = web::decode_first(&bytes).ok_or_else(invalid_json)?;
    if truncated || !rest.is_empty() {
        return Err(web::error(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ));
    }
    Ok(submission)
}

fn fail(error: &Error) -> Response {
    let status = match error {
        Error::InvalidFeedback | Error::InvalidMessage | Error::InvalidScreenshot => {
            StatusCode::BAD_REQUEST
        }
        Error::FeedbackNotFound | Error::NotAdmin => StatusCode::NOT_FOUND,
        Error::CheckAdmin(_) | Error::Database(..) => {
            tracing::error!(%error, "Feedback request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

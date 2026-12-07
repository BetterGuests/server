use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use uuid::Uuid;

use super::{BanService, Error, MAX_REQUEST_BODY_BYTES, Request};
use crate::web::{self, CurrentUser};

pub async fn list_bans(
    State(service): State<Arc<BanService>>,
    CurrentUser(admin_id): CurrentUser,
) -> Response {
    match service.list(admin_id).await {
        Ok(found) => web::json(StatusCode::OK, &serde_json::json!({ "bans": found })),
        Err(error) => fail(error),
    }
}

pub async fn create_ban(
    State(service): State<Arc<BanService>>,
    CurrentUser(admin_id): CurrentUser,
    body: Body,
) -> Response {
    let bytes = web::read_body(body, MAX_REQUEST_BODY_BYTES).await;
    let Some((request, rest)) = bytes.as_deref().and_then(web::decode_first::<Request>) else {
        return web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    if !rest.is_empty() {
        return web::error(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        );
    }
    match service.ban(admin_id, request).await {
        Ok(ban_id) => web::json(StatusCode::CREATED, &serde_json::json!({ "id": ban_id })),
        Err(error) => fail(error),
    }
}

pub async fn lift_ban(
    State(service): State<Arc<BanService>>,
    CurrentUser(admin_id): CurrentUser,
    Path(ban_id): Path<String>,
) -> Response {
    let Ok(ban_id) = Uuid::parse_str(&ban_id) else {
        return web::error(StatusCode::NOT_FOUND, &Error::BanNotFound.to_string());
    };
    match service.lift(admin_id, ban_id).await {
        Ok(()) => web::no_content(),
        Err(error) => fail(error),
    }
}

fn fail(error: Error) -> Response {
    let status = match error {
        Error::InvalidBan => StatusCode::BAD_REQUEST,
        Error::CannotBanAdmin => StatusCode::FORBIDDEN,
        Error::AccountNotFound | Error::BanNotFound | Error::NotAdmin => StatusCode::NOT_FOUND,
        Error::AlreadyBanned => StatusCode::CONFLICT,
        Error::Database(..) | Error::Failed(..) => {
            tracing::error!(%error, "Ban request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

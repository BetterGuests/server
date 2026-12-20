use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use uuid::Uuid;

use super::{Error, ManualIdService};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BODY_BYTES: usize = 1 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AskRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    issuer: String,
}

pub async fn ask_manual_check(
    State(service): State<Arc<ManualIdService>>,
    CurrentUser(account_id): CurrentUser,
    body: Body,
) -> Response {
    let request: Option<AskRequest> = web::read_body(body, MAX_REQUEST_BODY_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes));
    let Some(request) = request else {
        return web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    match service.ask(account_id, &request.issuer).await {
        Ok(()) => web::json(
            StatusCode::ACCEPTED,
            &serde_json::json!({ "status": "requested" }),
        ),
        Err(error) => fail(&error),
    }
}

pub async fn list_manual_checks(
    State(service): State<Arc<ManualIdService>>,
    CurrentUser(admin_id): CurrentUser,
) -> Response {
    match service.open(admin_id).await {
        Ok(open) => web::json(StatusCode::OK, &serde_json::json!({ "requests": open })),
        Err(error) => fail(&error),
    }
}

pub async fn verify_manual_check(
    State(service): State<Arc<ManualIdService>>,
    CurrentUser(admin_id): CurrentUser,
    Path(raw_id): Path<String>,
) -> Response {
    let Ok(account_id) = Uuid::parse_str(&raw_id) else {
        return fail(&Error::NotFound);
    };
    match service.verify(admin_id, account_id).await {
        Ok(()) => (
            StatusCode::NO_CONTENT,
            [(header::CACHE_CONTROL, "no-store")],
        )
            .into_response(),
        Err(error) => fail(&error),
    }
}

fn fail(error: &Error) -> Response {
    let status = match error {
        Error::NotPassportOnly => StatusCode::BAD_REQUEST,
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::OwnCheck => StatusCode::FORBIDDEN,
        Error::CheckAdmin(_) | Error::RecordPass(_) | Error::Database(..) => {
            tracing::error!(%error, "Manual ID check request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

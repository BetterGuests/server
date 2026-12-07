use std::sync::Arc;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Utc;

use super::current::summarize;
use super::{IdDeleter, StatusReader};
use crate::web::{self, MaybeUser};

pub struct VerificationHttp {
    status: Option<Arc<dyn StatusReader>>,
    deletion: Option<Arc<dyn IdDeleter>>,
}

impl VerificationHttp {
    pub fn new(
        status: Option<Arc<dyn StatusReader>>,
        deletion: Option<Arc<dyn IdDeleter>>,
    ) -> Self {
        Self { status, deletion }
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(&serde_json::json!({ "error": message })),
    )
        .into_response()
}

pub async fn delete_id_data(
    State(handler): State<Arc<VerificationHttp>>,
    MaybeUser(account): MaybeUser,
) -> Response {
    let Some(account_id) = account else {
        return error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    let Some(deletion) = &handler.deletion else {
        return error(StatusCode::NOT_FOUND, "ID data deletion is not available");
    };
    match deletion.delete_id_data(account_id).await {
        Ok(result) => web::json(StatusCode::OK, &result),
        Err(failure) => {
            tracing::error!(error = %failure, "Delete ID data");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not delete ID data",
            )
        }
    }
}

pub async fn get_status(
    State(handler): State<Arc<VerificationHttp>>,
    MaybeUser(account): MaybeUser,
) -> Response {
    let Some(account_id) = account else {
        return error(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    let Some(status) = &handler.status else {
        return error(StatusCode::NOT_FOUND, "status is not available");
    };
    match status.attempts(account_id).await {
        Ok(attempts) => web::json(StatusCode::OK, &summarize(&attempts, Utc::now())),
        Err(failure) => {
            tracing::error!(error = %failure, "Verification status");
            error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not read verification status",
            )
        }
    }
}

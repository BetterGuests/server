use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;

use super::{AccountDeletionService, BLOCKED_CODE, Error};
use crate::web::{self, CurrentUser};

type Service = State<Arc<AccountDeletionService>>;

pub async fn preview_deletion(
    State(service): Service,
    CurrentUser(account_id): CurrentUser,
) -> Response {
    match service.preview(account_id).await {
        Ok(preview) => web::json(StatusCode::OK, &preview),
        Err(error) => {
            tracing::error!(%error, "Preview account deletion");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not check your account",
            )
        }
    }
}

pub async fn delete_account(
    State(service): Service,
    CurrentUser(account_id): CurrentUser,
) -> Response {
    match service.delete(account_id).await {
        Ok(_) => web::no_content(),
        Err(error) => refusal(account_id, error),
    }
}

pub(super) fn refusal(account_id: uuid::Uuid, error: Error) -> Response {
    let message = error.to_string();
    match error {
        Error::Blocked(blockers) => web::json(
            StatusCode::CONFLICT,
            &serde_json::json!({ "blockers": blockers, "code": BLOCKED_CODE, "error": message }),
        ),
        Error::TurnedOff => web::error(StatusCode::FORBIDDEN, &message),
        Error::NoSuchLogin | Error::Database(..) | Error::Step(..) => {
            tracing::error!(%account_id, error = %message, "Delete account");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not delete your account",
            )
        }
    }
}

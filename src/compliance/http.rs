use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::{CODE_AGE_CONFIRMATION_REQUIRED, CODE_UNDERAGE, ComplianceService, Error};
use crate::web::{self, CurrentUser};

const MAX_BODY_BYTES: usize = 1 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AgeRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    date_of_birth: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ConsentRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    kind: String,
    #[serde(deserialize_with = "web::null_as_default")]
    policy_version: String,
}

async fn request_body<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    web::read_body(body, MAX_BODY_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes))
        .ok_or_else(|| web::error(StatusCode::BAD_REQUEST, "invalid request body"))
}

fn failed(error: &Error, context: &'static str, message: &str) -> Response {
    tracing::error!(%error, "{context}");
    web::error(StatusCode::INTERNAL_SERVER_ERROR, message)
}

pub async fn get_status(
    State(service): State<Arc<ComplianceService>>,
    CurrentUser(account_id): CurrentUser,
) -> Response {
    match service.status(account_id).await {
        Ok(status) => web::json(StatusCode::OK, &status),
        Err(error) => failed(&error, "Compliance status", "could not read status"),
    }
}

pub async fn confirm_age(
    State(service): State<Arc<ComplianceService>>,
    CurrentUser(account_id): CurrentUser,
    body: Body,
) -> Response {
    let request: AgeRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match service
        .confirm_age(account_id, &request.date_of_birth)
        .await
    {
        Ok(()) => web::no_content(),
        Err(Error::InvalidDateOfBirth) => {
            web::error(StatusCode::BAD_REQUEST, "enter a real date of birth")
        }
        Err(Error::Underage) => web::error_with_code(
            StatusCode::FORBIDDEN,
            "you must be 18 or older",
            CODE_UNDERAGE,
        ),
        Err(error) => failed(&error, "Confirm age", "could not save age confirmation"),
    }
}

pub async fn grant_consent(
    State(service): State<Arc<ComplianceService>>,
    CurrentUser(account_id): CurrentUser,
    body: Body,
) -> Response {
    let request: ConsentRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let granted = service
        .grant_consent(account_id, &request.kind, &request.policy_version)
        .await;
    match granted {
        Ok(()) => web::no_content(),
        Err(Error::InvalidConsent) => web::error(StatusCode::BAD_REQUEST, "unknown consent"),
        Err(error) => failed(&error, "Grant consent", "could not save consent"),
    }
}

pub async fn require_adult(
    State(service): State<Arc<ComplianceService>>,
    CurrentUser(account_id): CurrentUser,
    request: Request,
    next: Next,
) -> Response {
    match service.is_adult(account_id).await {
        Ok(true) => next.run(request).await,
        Ok(false) => web::error_with_code(
            StatusCode::FORBIDDEN,
            "confirm your age to continue",
            CODE_AGE_CONFIRMATION_REQUIRED,
        ),
        Err(error) => failed(&error, "Require adult", "could not check age confirmation"),
    }
}

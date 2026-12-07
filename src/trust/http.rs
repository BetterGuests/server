use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Error, Service};
use crate::listings::parse_date;
use crate::messages::query_values;
use crate::web::{self, MaybeUser};

const MAX_BODY: usize = 4 << 10;

type Api = State<Arc<Service>>;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AgreementInput {
    #[serde(deserialize_with = "web::null_as_default")]
    version: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ListingInput {
    #[serde(deserialize_with = "web::null_as_default")]
    required: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct TeamInput {
    #[serde(deserialize_with = "web::null_as_default")]
    required: bool,
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ClearanceInput {
    #[serde(deserialize_with = "web::null_as_default")]
    cleared: bool,
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

fn signed_in(user: MaybeUser) -> Result<Uuid, Response> {
    user.0
        .ok_or_else(|| web::error(StatusCode::UNAUTHORIZED, "sign in first"))
}

async fn decode<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    let bytes = web::read_body(body, MAX_BODY)
        .await
        .ok_or_else(|| web::error(StatusCode::PAYLOAD_TOO_LARGE, "request too large"))?;
    web::decode_first(&bytes)
        .map(|(input, _)| input)
        .ok_or_else(|| web::error(StatusCode::BAD_REQUEST, "invalid JSON request"))
}

pub async fn status(State(service): Api, user: MaybeUser) -> Response {
    match signed_in(user) {
        Ok(account) => respond(service.status(account).await),
        Err(response) => response,
    }
}

pub async fn sync_phone(State(service): Api, user: MaybeUser) -> Response {
    match signed_in(user) {
        Ok(account) => respond(service.sync_phone(account).await),
        Err(response) => response,
    }
}

pub async fn accept_agreement(State(service): Api, user: MaybeUser, body: Body) -> Response {
    let account = match signed_in(user) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let input: AgreementInput = match decode(body).await {
        Ok(input) => input,
        Err(response) => return response,
    };
    respond(service.accept_agreement(account, &input.version).await)
}

pub async fn requirements(
    State(service): Api,
    user: MaybeUser,
    RawQuery(query): RawQuery,
) -> Response {
    let account = match signed_in(user) {
        Ok(account) => account,
        Err(response) => return response,
    };
    let query = query.unwrap_or_default();
    let first = |name| {
        query_values(&query, name)
            .into_iter()
            .next()
            .unwrap_or_default()
    };
    let Ok(listing_id) = Uuid::parse_str(&first("listing_id")) else {
        return web::error(StatusCode::BAD_REQUEST, "listing_id is required");
    };
    let (Some(starts_on), Some(ends_on)) = (
        parse_date(&first("starts_on")),
        parse_date(&first("ends_on")),
    ) else {
        return web::error(StatusCode::BAD_REQUEST, &Error::BadDates.to_string());
    };
    respond(
        service
            .requirements(account, listing_id, starts_on, ends_on)
            .await,
    )
}

pub async fn listing_requirement(
    State(service): Api,
    user: MaybeUser,
    method: Method,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    let host = match signed_in(user) {
        Ok(host) => host,
        Err(response) => return response,
    };
    let Ok(listing_id) = Uuid::parse_str(&listing_id) else {
        return web::error(StatusCode::NOT_FOUND, &Error::NotListingHost.to_string());
    };
    if method == Method::PUT {
        let input: ListingInput = match decode(body).await {
            Ok(input) => input,
            Err(response) => return response,
        };
        if let Err(error) = service
            .set_listing_requirement(host, listing_id, input.required)
            .await
        {
            return failure(error);
        }
    }
    respond(
        service
            .listing_requirement(host, listing_id)
            .await
            .map(|required| serde_json::json!({ "required": required })),
    )
}

pub async fn team_requirement(
    State(service): Api,
    user: MaybeUser,
    Path(account_id): Path<String>,
    body: Body,
) -> Response {
    let admin = match signed_in(user) {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let Ok(account_id) = Uuid::parse_str(&account_id) else {
        return web::error(StatusCode::NOT_FOUND, "account not found");
    };
    let input: TeamInput = match decode(body).await {
        Ok(input) => input,
        Err(response) => return response,
    };
    respond(
        service
            .set_team_requirement(admin, account_id, input.required, input.reason.trim())
            .await
            .map(|()| serde_json::json!({ "required": input.required })),
    )
}

pub async fn link_clearance(
    State(service): Api,
    user: MaybeUser,
    Path(account_id): Path<String>,
    body: Body,
) -> Response {
    let admin = match signed_in(user) {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let Ok(account_id) = Uuid::parse_str(&account_id) else {
        return web::error(StatusCode::NOT_FOUND, "account not found");
    };
    let input: ClearanceInput = match decode(body).await {
        Ok(input) => input,
        Err(response) => return response,
    };
    respond(
        service
            .set_link_clearance(admin, account_id, input.cleared, input.reason.trim())
            .await
            .map(|()| serde_json::json!({ "cleared": input.cleared })),
    )
}

fn respond<T: Serialize>(outcome: Result<T, Error>) -> Response {
    match outcome {
        Ok(value) => web::json(StatusCode::OK, &value),
        Err(error) => failure(error),
    }
}

fn failure(error: Error) -> Response {
    let message = error.to_string();
    match error {
        Error::NoVerifiedPhone => {
            web::error_with_code(StatusCode::CONFLICT, &message, "phone_not_verified")
        }
        Error::AgreementOutdated | Error::ReasonRequired | Error::BadDates => {
            web::error(StatusCode::UNPROCESSABLE_ENTITY, &message)
        }
        Error::NotListingHost | Error::ListingNotFound => {
            web::error(StatusCode::NOT_FOUND, &message)
        }
        Error::NotAdmin => web::error(StatusCode::FORBIDDEN, &message),
        Error::Database(..) | Error::Storage(_) | Error::Check(..) => {
            tracing::error!(%error, "Trust request failed");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "something went wrong; nothing was changed",
            )
        }
    }
}

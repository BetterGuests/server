use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use uuid::Uuid;

use super::{Error, Input, Manager};
use crate::web::{self, CurrentUser};

pub(super) const MAX_BODY_BYTES: usize = 16 << 10;

pub struct AutoMessageApi {
    messages: Arc<dyn Manager>,
}

impl AutoMessageApi {
    pub fn new(messages: Arc<dyn Manager>) -> Self {
        Self { messages }
    }
}

type Api = State<Arc<AutoMessageApi>>;
type Params = Path<HashMap<String, String>>;

fn listing(params: &HashMap<String, String>) -> Result<Option<Uuid>, Response> {
    let Some(value) = params.get("listing_id").filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    Uuid::parse_str(value)
        .map(Some)
        .map_err(|_| service_error(Error::ListingNotFound))
}

fn listing_and_message(params: &HashMap<String, String>) -> Result<(Option<Uuid>, Uuid), Response> {
    let listing_id = listing(params)?;
    let message_id = params
        .get("auto_message_id")
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| service_error(Error::MessageNotFound))?;
    Ok((listing_id, message_id))
}

async fn input(body: Body) -> Result<Input, Response> {
    let invalid = || web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    let bytes = web::read_body(body, MAX_BODY_BYTES)
        .await
        .ok_or_else(invalid)?;
    let (input, rest) = web::decode_first(&bytes).ok_or_else(invalid)?;
    if !rest.is_empty() {
        return Err(web::error(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ));
    }
    Ok(input)
}

fn service_error(error: Error) -> Response {
    let status = match error {
        Error::ListingNotFound | Error::MessageNotFound => StatusCode::NOT_FOUND,
        Error::InvalidMessage(_) => StatusCode::BAD_REQUEST,
        Error::TooMany => StatusCode::CONFLICT,
        Error::Database(..) | Error::Stay(_) | Error::TimeOfDay(..) | Error::Send(_) => {
            tracing::error!(%error, "Automatic message request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

pub async fn list_auto_messages(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(params): Params,
) -> Response {
    let listing_id = match listing(&params) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match api.messages.overview(host_id, listing_id).await {
        Ok(overview) => web::json(StatusCode::OK, &overview),
        Err(error) => service_error(error),
    }
}

pub async fn create_auto_message(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let listing_id = match listing(&params) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    let input = match input(body).await {
        Ok(input) => input,
        Err(response) => return response,
    };
    match api.messages.create(host_id, listing_id, input).await {
        Ok(message) => web::json(StatusCode::CREATED, &message),
        Err(error) => service_error(error),
    }
}

pub async fn update_auto_message(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (listing_id, message_id) = match listing_and_message(&params) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    let input = match input(body).await {
        Ok(input) => input,
        Err(response) => return response,
    };
    match api
        .messages
        .update(host_id, listing_id, message_id, input)
        .await
    {
        Ok(message) => web::json(StatusCode::OK, &message),
        Err(error) => service_error(error),
    }
}

pub async fn delete_auto_message(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(params): Params,
) -> Response {
    let (listing_id, message_id) = match listing_and_message(&params) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    match api.messages.delete(host_id, listing_id, message_id).await {
        Ok(()) => web::no_content(),
        Err(error) => service_error(error),
    }
}

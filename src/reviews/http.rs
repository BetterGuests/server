use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use super::{
    Categories, CreateReviewInput, Creator, Error, MAX_BATCH_LISTINGS, PendingReview, Reader,
    Review, ReviewService, ReviewSummary, SummaryReader,
};
use crate::messages::query_values;
use crate::web::{self, CurrentUser};

const MAX_CREATE_BODY_BYTES: usize = 32 << 10;

pub struct ReviewApi {
    creator: Arc<dyn Creator>,
    reader: Arc<dyn Reader>,
    summaries: Option<Arc<dyn SummaryReader>>,
}

impl ReviewApi {
    pub fn new(creator: Arc<dyn Creator>, reader: Arc<dyn Reader>) -> Self {
        Self {
            creator,
            reader,
            summaries: None,
        }
    }

    pub fn with_summaries(mut self, summaries: Arc<dyn SummaryReader>) -> Self {
        self.summaries = Some(summaries);
        self
    }

    pub fn from_service(service: Arc<ReviewService>) -> Self {
        Self::new(service.clone(), service.clone()).with_summaries(service)
    }
}

type Api = State<Arc<ReviewApi>>;

pub(super) fn categories_object<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Categories>, D::Error> {
    Option::<serde_json::Map<String, serde_json::Value>>::deserialize(deserializer)?
        .map(|object| serde_json::from_value(object.into()).map_err(D::Error::custom))
        .transpose()
}

#[derive(Serialize)]
struct ListedReviews {
    reviews: Vec<Review>,
}

#[derive(Serialize)]
struct ListedPending {
    pending: Vec<PendingReview>,
}

fn reply<T: Serialize>(status: StatusCode, body: &T) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(body),
    )
        .into_response()
}

fn refuse(status: StatusCode, message: &str) -> Response {
    reply(status, &serde_json::json!({ "error": message }))
}

fn review_error(error: Error) -> Response {
    let status = match error {
        Error::InvalidReview(_) => StatusCode::BAD_REQUEST,
        Error::BookingNotReviewable => StatusCode::FORBIDDEN,
        Error::BookingNotFound | Error::ConversationNotFound => StatusCode::NOT_FOUND,
        Error::ReviewAlreadyExists | Error::ReviewWindowClosed => StatusCode::CONFLICT,
        Error::Database { .. } => {
            tracing::error!(%error, "Review request");
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "something went wrong with reviews",
            );
        }
    };
    refuse(status, &error.to_string())
}

fn respond<T: Serialize>(outcome: Result<T, Error>) -> Response {
    match outcome {
        Ok(value) => reply(StatusCode::OK, &value),
        Err(error) => review_error(error),
    }
}

fn identify(path_value: &str, missing: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(path_value).map_err(|_| refuse(StatusCode::NOT_FOUND, missing))
}

fn listing(path_value: &str) -> Result<Uuid, Response> {
    identify(path_value, "listing not found")
}

fn booking(path_value: &str) -> Result<Uuid, Response> {
    identify(path_value, &Error::BookingNotFound.to_string())
}

pub async fn create_review(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    body: Body,
) -> Response {
    let invalid = || refuse(StatusCode::BAD_REQUEST, "invalid JSON request");
    let Some(bytes) = web::read_body(body, MAX_CREATE_BODY_BYTES).await else {
        return invalid();
    };
    let Some((input, rest)) = web::decode_first::<CreateReviewInput>(&bytes) else {
        return invalid();
    };
    if !rest.is_empty() {
        return refuse(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        );
    }
    match api.creator.create_review(actor_id, input).await {
        Ok(review) => reply(StatusCode::CREATED, &review),
        Err(error) => review_error(error),
    }
}

pub async fn listing_reviews(State(api): Api, Path(listing_id): Path<String>) -> Response {
    match listing(&listing_id) {
        Ok(listing_id) => respond(api.reader.for_listing(listing_id).await),
        Err(response) => response,
    }
}

pub async fn reviews_for_listings(State(api): Api, RawQuery(query): RawQuery) -> Response {
    let raw = query_values(query.as_deref().unwrap_or_default(), "listing_id");
    if raw.len() > MAX_BATCH_LISTINGS {
        return refuse(StatusCode::BAD_REQUEST, "too many listings");
    }
    let Ok(listing_ids) = raw
        .iter()
        .map(|value| Uuid::parse_str(value))
        .collect::<Result<Vec<_>, _>>()
    else {
        return refuse(StatusCode::BAD_REQUEST, "invalid listing_id");
    };
    respond(
        api.reader
            .for_listings(&listing_ids)
            .await
            .map(|reviews| ListedReviews { reviews }),
    )
}

pub async fn listing_review_summary(State(api): Api, Path(listing_id): Path<String>) -> Response {
    let listing_id = match listing(&listing_id) {
        Ok(listing_id) => listing_id,
        Err(response) => return response,
    };
    match &api.summaries {
        Some(summaries) => respond(summaries.listing_summary(listing_id).await),
        None => reply(StatusCode::OK, &ReviewSummary::default()),
    }
}

pub async fn booking_guest_review_summary(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    let booking_id = match booking(&booking_id) {
        Ok(booking_id) => booking_id,
        Err(response) => return response,
    };
    match &api.summaries {
        Some(summaries) => respond(summaries.booking_guest_summary(host_id, booking_id).await),
        None => reply(StatusCode::OK, &ReviewSummary::default()),
    }
}

pub async fn booking_reviews(
    State(api): Api,
    CurrentUser(actor_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    match booking(&booking_id) {
        Ok(booking_id) => respond(api.reader.for_booking(actor_id, booking_id).await),
        Err(response) => response,
    }
}

pub async fn booking_guest_reviews(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    match booking(&booking_id) {
        Ok(booking_id) => respond(api.reader.about_booking_guest(host_id, booking_id).await),
        Err(response) => response,
    }
}

pub async fn conversation_guest_reviews(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(conversation_id): Path<String>,
) -> Response {
    match identify(&conversation_id, &Error::ConversationNotFound.to_string()) {
        Ok(conversation_id) => respond(
            api.reader
                .about_conversation_guest(host_id, conversation_id)
                .await,
        ),
        Err(response) => response,
    }
}

pub async fn reviews_about_me(State(api): Api, CurrentUser(actor_id): CurrentUser) -> Response {
    respond(api.reader.about_me(actor_id).await)
}

pub async fn pending_reviews(State(api): Api, CurrentUser(actor_id): CurrentUser) -> Response {
    respond(
        api.reader
            .pending(actor_id)
            .await
            .map(|pending| ListedPending { pending }),
    )
}

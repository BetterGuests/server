use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use uuid::Uuid;

use super::{Booking, BookingService, CreateBookingInput, Detail, Error};
use crate::listings::parse_date;
use crate::web::{self, MaybeUser};

pub const VERIFICATION_REQUIRED_CODE: &str = "verification_required";
pub const STEPS_REQUIRED_CODE: &str = "steps_required";
pub const BOOKING_REFUSED_CODE: &str = "booking_refused";
pub const TRIP_OVERLAP_CODE: &str = "trip_overlap";
pub const PRICE_CHANGED_CODE: &str = "price_changed";
pub const APP_UPDATE_NEEDED_CODE: &str = "app_update_needed";
const HOST_CHECKOUT_ONLY_CODE: &str = "host_checkout_only";
const CHECKOUT_ENDED_CODE: &str = "checkout_ended";
const PAYMENT_FAILED_CODE: &str = "payment_failed";
const DATES_TAKEN_CODE: &str = "dates_taken";
const BOOKING_SYSTEM_UNAVAILABLE_CODE: &str = "booking_system_unavailable";

const MAX_CREATE_BODY_BYTES: usize = 1 << 20;
const MAX_DECLINE_BODY_BYTES: usize = 4096;

#[async_trait]
pub trait BookingCreator: Send + Sync {
    async fn create_booking(
        &self,
        guest_id: Uuid,
        input: CreateBookingInput,
    ) -> Result<Booking, Error>;
}

#[async_trait]
pub trait BookingReader: Send + Sync {
    async fn get(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Detail, Error>;
    async fn list_for_guest(&self, guest_id: Uuid) -> Result<Vec<Detail>, Error>;
    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error>;
    async fn list_requests_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error>;
}

#[async_trait]
pub trait BookingResponder: Send + Sync {
    async fn approve(&self, host_id: Uuid, booking_id: Uuid) -> Result<Detail, Error>;
    async fn decline(&self, host_id: Uuid, booking_id: Uuid, reason: &str)
    -> Result<Detail, Error>;
    async fn cancel(&self, guest_id: Uuid, booking_id: Uuid) -> Result<Detail, Error>;
    async fn continue_checkout(&self, guest_id: Uuid, booking_id: Uuid) -> Result<String, Error>;
}

#[async_trait]
impl BookingCreator for BookingService {
    async fn create_booking(
        &self,
        guest_id: Uuid,
        input: CreateBookingInput,
    ) -> Result<Booking, Error> {
        BookingService::create_booking(self, guest_id, input).await
    }
}

#[async_trait]
impl BookingReader for BookingService {
    async fn get(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        BookingService::get(self, actor_id, booking_id).await
    }

    async fn list_for_guest(&self, guest_id: Uuid) -> Result<Vec<Detail>, Error> {
        BookingService::list_for_guest(self, guest_id).await
    }

    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        BookingService::list_for_host(self, host_id).await
    }

    async fn list_requests_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        BookingService::list_requests_for_host(self, host_id).await
    }
}

#[async_trait]
impl BookingResponder for BookingService {
    async fn approve(&self, host_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        BookingService::approve(self, host_id, booking_id).await
    }

    async fn decline(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        reason: &str,
    ) -> Result<Detail, Error> {
        BookingService::decline(self, host_id, booking_id, reason).await
    }

    async fn cancel(&self, guest_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        BookingService::cancel(self, guest_id, booking_id).await
    }

    async fn continue_checkout(&self, guest_id: Uuid, booking_id: Uuid) -> Result<String, Error> {
        BookingService::continue_checkout(self, guest_id, booking_id).await
    }
}

pub struct BookingApi {
    creator: Arc<dyn BookingCreator>,
    reader: Option<Arc<dyn BookingReader>>,
    responder: Option<Arc<dyn BookingResponder>>,
}

impl BookingApi {
    pub fn new(creator: Arc<dyn BookingCreator>) -> Self {
        Self {
            creator,
            reader: None,
            responder: None,
        }
    }

    pub fn with_reader(mut self, reader: Arc<dyn BookingReader>) -> Self {
        self.reader = Some(reader);
        self
    }

    pub fn with_responder(mut self, responder: Arc<dyn BookingResponder>) -> Self {
        self.responder = Some(responder);
        self
    }

    fn reader(&self) -> &dyn BookingReader {
        self.reader
            .as_deref()
            .expect("booking reader is not configured")
    }

    fn responder(&self) -> &dyn BookingResponder {
        self.responder
            .as_deref()
            .expect("booking responder is not configured")
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CreateBookingRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    listing_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    starts_on: String,
    #[serde(deserialize_with = "web::null_as_default")]
    ends_on: String,
    expected_total_cents: Option<i64>,
    #[serde(deserialize_with = "web::null_as_default")]
    can_take_payment: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DeclineBookingRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

fn failure(status: StatusCode, message: &str) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(&serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn signed_in(user: MaybeUser) -> Result<Uuid, Response> {
    user.0
        .ok_or_else(|| failure(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED))
}

fn actor_and_booking(user: MaybeUser, booking_id: &str) -> Result<(Uuid, Uuid), Response> {
    let actor_id = signed_in(user)?;
    let booking_id = Uuid::parse_str(booking_id)
        .map_err(|_| failure(StatusCode::BAD_REQUEST, "booking_id must be a UUID"))?;
    Ok((actor_id, booking_id))
}

pub async fn create_booking(
    State(api): State<Arc<BookingApi>>,
    user: MaybeUser,
    body: Body,
) -> Response {
    let guest_id = match signed_in(user) {
        Ok(guest_id) => guest_id,
        Err(response) => return response,
    };
    let invalid_json = || failure(StatusCode::BAD_REQUEST, "invalid JSON request");
    let Some(bytes) = web::read_body(body, MAX_CREATE_BODY_BYTES).await else {
        return invalid_json();
    };
    let Some((request, rest)) = web::decode_first::<CreateBookingRequest>(&bytes) else {
        return invalid_json();
    };
    if !rest.is_empty() {
        return failure(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        );
    }
    let Some(starts_on) = parse_date(&request.starts_on) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "starts_on must be a YYYY-MM-DD date",
        );
    };
    let Some(ends_on) = parse_date(&request.ends_on) else {
        return failure(StatusCode::BAD_REQUEST, "ends_on must be a YYYY-MM-DD date");
    };

    let input = CreateBookingInput {
        listing_id: request.listing_id,
        starts_on,
        ends_on,
        expected_total_cents: request.expected_total_cents,
        can_take_payment: request.can_take_payment,
    };
    match api.creator.create_booking(guest_id, input).await {
        Ok(booking) => web::json(StatusCode::CREATED, &booking),
        Err(error) => create_failure(error),
    }
}

pub fn create_failure(error: Error) -> Response {
    let message = error.to_string();
    match error {
        Error::StepsRequired(missing) => {
            let code = if missing.len() == 1 && missing[0] == "id_check" {
                VERIFICATION_REQUIRED_CODE
            } else {
                STEPS_REQUIRED_CODE
            };
            web::json(
                StatusCode::FORBIDDEN,
                &serde_json::json!({ "error": message, "code": code, "missing": missing }),
            )
        }
        Error::BookingRefused => {
            web::error_with_code(StatusCode::FORBIDDEN, &message, BOOKING_REFUSED_CODE)
        }
        Error::PriceChanged { total_cents } => web::json(
            StatusCode::CONFLICT,
            &serde_json::json!({ "error": message, "code": PRICE_CHANGED_CODE, "total_cents": total_cents }),
        ),
        Error::InvalidBooking(_) => failure(StatusCode::BAD_REQUEST, &message),
        Error::VerificationRequired => (
            StatusCode::FORBIDDEN,
            [(header::CONTENT_TYPE, "application/json")],
            web::encode(
                &serde_json::json!({ "error": message, "code": VERIFICATION_REQUIRED_CODE }),
            ),
        )
            .into_response(),
        Error::TripOverlaps | Error::TripOverlap(_) => {
            web::error_with_code(StatusCode::CONFLICT, &message, TRIP_OVERLAP_CODE)
        }
        Error::AppUpdateNeeded => {
            web::error_with_code(StatusCode::CONFLICT, &message, APP_UPDATE_NEEDED_CODE)
        }
        Error::HostCheckoutOnly => {
            web::error_with_code(StatusCode::CONFLICT, &message, HOST_CHECKOUT_ONLY_CODE)
        }
        Error::CheckoutUnavailable => failure(StatusCode::BAD_GATEWAY, &message),
        Error::BookingOverlaps
        | Error::ListingPaused
        | Error::OwnListing
        | Error::StayTooShort(_)
        | Error::TooManyOpenRequests => failure(StatusCode::CONFLICT, &message),
        error => {
            tracing::error!(%error, "Create booking");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not create booking",
            )
        }
    }
}

fn service_failure(operation: &str, error: Error) -> Response {
    let message = error.to_string();
    match error {
        Error::DeclineReasonTooLong | Error::DeclineReasonContact => {
            failure(StatusCode::BAD_REQUEST, &message)
        }
        Error::BookingNotFound => failure(StatusCode::NOT_FOUND, "booking not found"),
        Error::HostIdRequired => {
            web::error_with_code(StatusCode::FORBIDDEN, &message, VERIFICATION_REQUIRED_CODE)
        }
        Error::BookingRefused => {
            web::error_with_code(StatusCode::CONFLICT, &message, BOOKING_REFUSED_CODE)
        }
        Error::CheckoutEnded => {
            web::error_with_code(StatusCode::CONFLICT, &message, CHECKOUT_ENDED_CODE)
        }
        Error::PaymentFailed => {
            web::error_with_code(StatusCode::CONFLICT, &message, PAYMENT_FAILED_CODE)
        }
        Error::DatesTaken => web::error_with_code(StatusCode::CONFLICT, &message, DATES_TAKEN_CODE),
        Error::BookingSystemUnavailable => web::error_with_code(
            StatusCode::CONFLICT,
            &message,
            BOOKING_SYSTEM_UNAVAILABLE_CODE,
        ),
        Error::CheckoutUnavailable => failure(StatusCode::BAD_GATEWAY, &message),
        Error::NotAwaitingApproval
        | Error::NotCancellable
        | Error::PaymentsPaused
        | Error::StayAlreadyStarted
        | Error::GuestBanned
        | Error::HostBillingRequired
        | Error::ListingPaused
        | Error::BookingOverlaps => failure(StatusCode::CONFLICT, &message),
        error => {
            tracing::error!(%error, "{operation}");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not complete the request",
            )
        }
    }
}

fn detail_response(operation: &str, outcome: Result<Detail, Error>) -> Response {
    match outcome {
        Ok(detail) => web::json(StatusCode::OK, &detail),
        Err(error) => service_failure(operation, error),
    }
}

fn list_response(operation: &str, outcome: Result<Vec<Detail>, Error>) -> Response {
    match outcome {
        Ok(details) => web::json(StatusCode::OK, &serde_json::json!({ "bookings": details })),
        Err(error) => service_failure(operation, error),
    }
}

pub async fn get_booking(
    State(api): State<Arc<BookingApi>>,
    user: MaybeUser,
    Path(booking_id): Path<String>,
) -> Response {
    match actor_and_booking(user, &booking_id) {
        Ok((actor_id, booking_id)) => {
            detail_response("Get booking", api.reader().get(actor_id, booking_id).await)
        }
        Err(response) => response,
    }
}

pub async fn list_my_bookings(State(api): State<Arc<BookingApi>>, user: MaybeUser) -> Response {
    match signed_in(user) {
        Ok(guest_id) => list_response("List bookings", api.reader().list_for_guest(guest_id).await),
        Err(response) => response,
    }
}

pub async fn list_host_bookings(State(api): State<Arc<BookingApi>>, user: MaybeUser) -> Response {
    match signed_in(user) {
        Ok(host_id) => list_response(
            "List host bookings",
            api.reader().list_for_host(host_id).await,
        ),
        Err(response) => response,
    }
}

pub async fn list_host_requests(State(api): State<Arc<BookingApi>>, user: MaybeUser) -> Response {
    match signed_in(user) {
        Ok(host_id) => list_response(
            "List booking requests",
            api.reader().list_requests_for_host(host_id).await,
        ),
        Err(response) => response,
    }
}

pub async fn approve_booking(
    State(api): State<Arc<BookingApi>>,
    user: MaybeUser,
    Path(booking_id): Path<String>,
) -> Response {
    match actor_and_booking(user, &booking_id) {
        Ok((host_id, booking_id)) => detail_response(
            "Respond to booking",
            api.responder().approve(host_id, booking_id).await,
        ),
        Err(response) => response,
    }
}

pub async fn decline_booking(
    State(api): State<Arc<BookingApi>>,
    user: MaybeUser,
    Path(booking_id): Path<String>,
    body: Body,
) -> Response {
    let Some(input) = decline_request(body).await else {
        return failure(StatusCode::BAD_REQUEST, "invalid request body");
    };
    match actor_and_booking(user, &booking_id) {
        Ok((host_id, booking_id)) => detail_response(
            "Respond to booking",
            api.responder()
                .decline(host_id, booking_id, &input.reason)
                .await,
        ),
        Err(response) => response,
    }
}

async fn decline_request(body: Body) -> Option<DeclineBookingRequest> {
    let bytes = web::read_body(body, MAX_DECLINE_BODY_BYTES).await?;
    if bytes.iter().all(|byte| b" \t\r\n".contains(byte)) {
        return Some(DeclineBookingRequest::default());
    }
    web::decode_first(&bytes).map(|(request, _)| request)
}

pub async fn cancel_booking(
    State(api): State<Arc<BookingApi>>,
    user: MaybeUser,
    Path(booking_id): Path<String>,
) -> Response {
    match actor_and_booking(user, &booking_id) {
        Ok((guest_id, booking_id)) => detail_response(
            "Respond to booking",
            api.responder().cancel(guest_id, booking_id).await,
        ),
        Err(response) => response,
    }
}

pub async fn continue_checkout(
    State(api): State<Arc<BookingApi>>,
    user: MaybeUser,
    Path(booking_id): Path<String>,
) -> Response {
    let (guest_id, booking_id) = match actor_and_booking(user, &booking_id) {
        Ok(found) => found,
        Err(response) => return response,
    };
    match api
        .responder()
        .continue_checkout(guest_id, booking_id)
        .await
    {
        Ok(url) => web::json(StatusCode::OK, &serde_json::json!({ "checkout_url": url })),
        Err(error) => service_failure("Continue checkout", error),
    }
}

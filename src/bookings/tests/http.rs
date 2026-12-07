use std::sync::Arc;

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::Response;
use http_body_util::BodyExt;
use uuid::Uuid;

use super::super::*;
use super::stubs::*;
use crate::web::MaybeUser;

pub struct CreatorStub(pub Option<fn() -> Error>);

#[async_trait]
impl BookingCreator for CreatorStub {
    async fn create_booking(&self, _: Uuid, _: CreateBookingInput) -> Result<Booking, Error> {
        self.0.map_or_else(
            || {
                Ok(Booking {
                    id: Uuid::new_v4(),
                    status: Status::Confirmed,
                    ..Booking::default()
                })
            },
            |fails| Err(fails()),
        )
    }
}

pub async fn body_of(response: Response) -> String {
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    String::from_utf8(bytes.to_vec()).unwrap()
}

pub async fn post(fails: Option<fn() -> Error>, user: Option<Uuid>, body: String) -> Response {
    create_booking(
        State(Arc::new(BookingApi::new(Arc::new(CreatorStub(fails))))),
        MaybeUser(user),
        Body::from(body),
    )
    .await
}

fn request_body(starts_on: &str, extra: &str) -> String {
    format!(
        r#"{{"listing_id":"{}","starts_on":"{starts_on}","ends_on":"2026-06-15"{extra}}}"#,
        Uuid::new_v4()
    )
}

async fn signed_in_post(fails: Option<fn() -> Error>, body: String) -> Response {
    post(fails, Some(Uuid::new_v4()), body).await
}

#[tokio::test]
async fn create_booking_rejects_unauthenticated_requests() {
    let response = post(None, None, "{}".to_owned()).await;
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(response.headers().get(header::CACHE_CONTROL).is_none());
}

#[tokio::test]
async fn create_booking_returns_the_created_booking() {
    let response = signed_in_post(None, request_body("2026-06-10", "")).await;
    assert_eq!(response.status(), StatusCode::CREATED);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
}

#[tokio::test]
async fn create_booking_rejects_bad_requests() {
    let cases = [
        (
            request_body("not-a-date", ""),
            "starts_on must be a YYYY-MM-DD date",
        ),
        (
            request_body("2026-6-10", ""),
            "starts_on must be a YYYY-MM-DD date",
        ),
        (
            request_body(&"2".repeat(2 << 20), ""),
            "invalid JSON request",
        ),
        (
            request_body("2026-06-10", r#","unexpected":"field""#),
            "invalid JSON request",
        ),
        (
            request_body("2026-06-10", "") + "{}",
            "request body must contain one JSON object",
        ),
    ];
    for (body, message) in cases {
        let response = signed_in_post(None, body).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{message}");
        assert_eq!(
            body_of(response).await,
            format!("{{\"error\":\"{message}\"}}\n")
        );
    }
}

#[tokio::test]
async fn create_booking_maps_errors_to_status_codes() {
    type Case = (fn() -> Error, StatusCode, &'static str);
    let cases: [Case; 7] = [
        (
            || Error::InvalidBooking(String::new()),
            StatusCode::BAD_REQUEST,
            r#"{"error":"invalid booking"}"#,
        ),
        (
            || Error::BookingOverlaps,
            StatusCode::CONFLICT,
            r#"{"error":"listing is already booked for part of that date range"}"#,
        ),
        (
            || Error::VerificationRequired,
            StatusCode::FORBIDDEN,
            r#"{"code":"verification_required","error":"a current ID verification is required to book"}"#,
        ),
        (
            || Error::StepsRequired(vec!["id_check".to_owned()]),
            StatusCode::FORBIDDEN,
            r#"{"code":"verification_required","error":"finish verifying your account before booking: id_check","missing":["id_check"]}"#,
        ),
        (
            || Error::StepsRequired(vec!["phone".to_owned(), "agreement".to_owned()]),
            StatusCode::FORBIDDEN,
            r#"{"code":"steps_required","error":"finish verifying your account before booking: phone, agreement","missing":["phone","agreement"]}"#,
        ),
        (
            || Error::PriceChanged {
                total_cents: 75_000,
            },
            StatusCode::CONFLICT,
            r#"{"code":"price_changed","error":"the price changed, check the new total","total_cents":75000}"#,
        ),
        (
            || Error::Other(anyhow::anyhow!("deadline")),
            StatusCode::INTERNAL_SERVER_ERROR,
            r#"{"error":"could not create booking"}"#,
        ),
    ];
    for (fails, status, body) in cases {
        let response = signed_in_post(Some(fails), request_body("2026-06-10", "")).await;
        assert_eq!(response.status(), status);
        assert_eq!(body_of(response).await, format!("{body}\n"));
    }
}

#[tokio::test]
async fn a_decline_body_is_optional_but_must_be_an_object_when_sent() {
    let fixture = approval_fixture();
    let api = Arc::new(
        BookingApi::new(Arc::new(CreatorStub(None))).with_responder(Arc::new(fixture.service)),
    );
    for (body, status) in [
        ("", StatusCode::OK),
        ("null", StatusCode::OK),
        (r#"{"reason":null,"other":1} trailing"#, StatusCode::OK),
        ("{", StatusCode::BAD_REQUEST),
        ("[]", StatusCode::BAD_REQUEST),
    ] {
        let response = decline_booking(
            State(api.clone()),
            MaybeUser(Some(fixture.detail.host_id)),
            Path(fixture.detail.booking.id.to_string()),
            Body::from(body),
        )
        .await;
        assert_eq!(response.status(), status, "{body:?}");
    }
}

#[test]
fn booking_json_matches_the_wire_format() {
    let booking = Booking {
        starts_on: date(2026, 6, 10),
        ends_on: date(2026, 6, 12),
        created_at: at(2026, 6, 1, 8, 30)(),
        expected_total_cents: Some(1),
        ..Booking::default()
    };
    assert_eq!(
        serde_json::to_string(&booking).unwrap(),
        r#"{"id":"00000000-0000-0000-0000-000000000000","listing_id":"00000000-0000-0000-0000-000000000000","guest_id":"00000000-0000-0000-0000-000000000000","status":"requested","starts_on":"2026-06-10T00:00:00Z","ends_on":"2026-06-12T00:00:00Z","created_at":"2026-06-01T08:30:00Z","discount_percent":0}"#
    );
}

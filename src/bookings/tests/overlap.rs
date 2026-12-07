use std::sync::Arc;

use axum::http::StatusCode;
use uuid::Uuid;

use super::super::*;
use super::http::{body_of, post};
use super::stubs::*;

#[tokio::test]
async fn a_second_trip_on_the_same_dates_is_refused_and_names_the_first() {
    for status in [Status::Requested, Status::Confirmed] {
        let guest_id = Uuid::new_v4();
        let other = Detail {
            booking: Booking {
                id: Uuid::new_v4(),
                guest_id,
                status,
                ..Booking::default()
            },
            ..Detail::default()
        };
        let store = Arc::new(StoreStub::default());
        let details = DetailStub::holding(DetailState {
            detail: other.clone(),
            overlapping: vec![other.clone()],
            ..DetailState::default()
        });
        let outcome = service_with(store.clone())
            .with_details(details.clone())
            .create_booking(guest_id, stay(later(today(), 20), 3))
            .await;
        let Err(Error::TripOverlap(trip)) = outcome else {
            panic!("{status:?}: {outcome:?}");
        };
        assert_eq!(trip.booking.id, other.booking.id);
        assert_eq!(store.created(), None);
        assert!(!details.0.lock().unwrap().cancelled);
    }
}

#[tokio::test]
async fn trip_overlap_is_a_conflict_the_web_can_recognise() {
    let body = format!(
        r#"{{"listing_id":"{}","starts_on":"2027-01-01","ends_on":"2027-01-03"}}"#,
        Uuid::new_v4()
    );
    let response = post(
        Some(|| Error::TripOverlap(Box::default())),
        Some(Uuid::new_v4()),
        body,
    )
    .await;
    assert_eq!(response.status(), StatusCode::CONFLICT);
    assert!(body_of(response).await.contains(r#""code":"trip_overlap""#));
}

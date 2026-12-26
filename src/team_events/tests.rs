use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::get;
use chrono::{Days, TimeDelta, TimeZone};
use tower::ServiceExt;

use super::http::timestamp;
use super::service::FEED_LOOKBACK;
use super::*;
use crate::bookings::{BookingService, CreateBookingInput, PostgresBookingStore};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::testing;
use crate::web::CurrentUser;

#[derive(Default)]
struct StubStore {
    got: Mutex<Option<Query>>,
}

#[async_trait]
impl Store for StubStore {
    async fn events(&self, _: Uuid, query: &Query) -> Result<Vec<Event>, Error> {
        *self.got.lock().unwrap() = Some(query.clone());
        Ok(Vec::new())
    }
}

struct StubAdmins(bool);

#[async_trait]
impl AdminChecker for StubAdmins {
    async fn is_admin(&self, _: Uuid) -> Result<bool, BoxError> {
        Ok(self.0)
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap()
}

fn service(admin: bool) -> (Arc<TeamEventsService>, Arc<StubStore>) {
    let store = Arc::new(StubStore::default());
    (
        Arc::new(TeamEventsService::with_clock(
            store.clone(),
            Arc::new(StubAdmins(admin)),
            now,
        )),
        store,
    )
}

#[tokio::test]
async fn feed_hides_from_non_admins() {
    let (service, _) = service(false);
    assert!(matches!(
        service.feed(Uuid::new_v4(), None, &[]).await,
        Err(Error::NotAdmin)
    ));
}

#[tokio::test]
async fn feed_rejects_unknown_kinds() {
    let (service, _) = service(true);
    let refused = service
        .feed(Uuid::new_v4(), None, &["drop_table".to_owned()])
        .await;
    assert!(matches!(refused, Err(Error::InvalidKind(_))));
}

#[tokio::test]
async fn feed_reads_every_kind_within_the_lookback_by_default() {
    let (service, store) = service(true);
    service.feed(Uuid::new_v4(), None, &[]).await.unwrap();
    let got = store.got.lock().unwrap().clone().unwrap();
    assert_eq!(got.kinds, ALL_KINDS);
    assert_eq!(got.since, now() - FEED_LOOKBACK);
    assert_eq!(got.limit, 150);
}

#[tokio::test]
async fn feed_keeps_a_recent_since_for_polling() {
    let (service, store) = service(true);
    let since = now() - TimeDelta::minutes(1);
    service
        .feed(
            Uuid::new_v4(),
            Some(since),
            &["booking_requested".to_owned()],
        )
        .await
        .unwrap();
    let got = store.got.lock().unwrap().clone().unwrap();
    assert_eq!(got.since, since);
    assert_eq!(got.kinds, [Kind::BookingRequested]);
}

#[test]
fn since_is_read_as_before() {
    assert!(timestamp("2026-11-25T12:00:00Z").is_some());
    assert!(timestamp("2026-11-25T12:00:00.123456789+02:00").is_some());
    assert!(timestamp("2026-11-25t12:00:00z").is_none());
    assert!(timestamp("2026-11-25 12:00:00Z").is_none());
    assert!(timestamp("2026-11-25").is_none());
}

#[tokio::test]
async fn the_route_answers_as_before() {
    let cases = [
        ("/events?since=yesterday", StatusCode::BAD_REQUEST),
        ("/events?kind=booking_requested,", StatusCode::BAD_REQUEST),
        (
            "/events?kind=booking_requested,%20review_posted",
            StatusCode::OK,
        ),
        ("/events?since=&kind=", StatusCode::OK),
    ];
    for (uri, want) in cases {
        let mut request = Request::get(uri).body(Body::empty()).unwrap();
        request.extensions_mut().insert(CurrentUser(Uuid::new_v4()));
        let response = Router::new()
            .route("/events", get(team_event_feed))
            .with_state(service(true).0)
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), want, "{uri}");
    }
}

#[tokio::test]
async fn the_team_feed_shows_bookings_and_payments_only_to_admins() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(superuser) = testing::superuser_pool().await else {
        return;
    };
    let (host, guest, admin) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    for account in [host, guest, admin] {
        testing::sign_up(&pool, account).await;
    }
    let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host,
            CreateListingInput {
                title: "Feed House".to_owned(),
                description: "A complete listing used by the team feed integration test."
                    .to_owned(),
                address: Address {
                    line1: format!("1 Feed Way {}", testing::unique_street_code()),
                    city: "Phoenix".to_owned(),
                    country_code: "US".to_owned(),
                    latitude: 33.45,
                    longitude: -112.07,
                    ..Address::default()
                },
                listing_type: ListingType::ENTIRE_PLACE,
                property_type: PropertyType::HOUSE,
                max_guests: 4,
                minimum_age_to_book: 21,
                bedrooms: 2,
                beds: 2,
                bathrooms: 1.0,
                amenities: vec![Amenity::WIFI],
                ..CreateListingInput::default()
            },
        )
        .await
        .expect("create listing");
    sqlx::query("UPDATE app.listings SET status = 'published', published_at = now() WHERE id = $1")
        .bind(listing.id)
        .execute(&superuser)
        .await
        .unwrap();
    let starts_on = Utc::now().date_naive() + Days::new(30);
    let booking = BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone())))
        .create_booking(
            guest,
            CreateBookingInput {
                listing_id: listing.id,
                starts_on,
                ends_on: starts_on + Days::new(2),
                expected_total_cents: None,
                can_take_payment: false,
            },
        )
        .await
        .expect("create booking");
    sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
        .bind(admin)
        .bind(format!("{admin}@team.test"))
        .execute(&superuser)
        .await
        .unwrap();

    let store = PostgresTeamEventsStore::new(pool.clone());
    let query = Query {
        since: Utc::now() - TimeDelta::hours(1),
        kinds: ALL_KINDS.to_vec(),
        limit: 500,
    };

    let events = store.events(admin, &query).await.unwrap();
    let seen = |kind: Kind| {
        events
            .iter()
            .find(|event| event.listing_id == Some(listing.id) && event.kind == kind)
    };
    assert!(seen(Kind::ListingPublished).is_some());
    let requested = seen(Kind::BookingRequested).expect("admin feed is missing the request");
    assert_eq!(requested.latitude, Some(33.45));
    assert_eq!(requested.guest_account_id, Some(guest));
    assert_eq!(requested.ref_id, booking.id);

    let strangers = store.events(Uuid::new_v4(), &query).await.unwrap();
    assert!(
        !strangers
            .iter()
            .any(|event| event.kind == Kind::BookingRequested && event.ref_id == booking.id)
    );

    sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
        .bind(admin)
        .execute(&superuser)
        .await
        .unwrap();
}

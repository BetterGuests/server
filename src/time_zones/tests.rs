use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::listings::{
    Address, CreateListingInput, Listing, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::stays::{self, ArrivalDetails, GuideInput, GuideStore, PostgresStayStore, Schedule};
use crate::testing;

struct LocatorStub;

impl Locator for LocatorStub {
    fn zone_at(&self, latitude: f64, _: f64) -> Option<String> {
        match latitude as i64 {
            1 => Some("America/Los_Angeles".to_owned()),
            2 => Some("America/New_York".to_owned()),
            _ => None,
        }
    }
}

struct BackfillStoreStub {
    listings: Vec<ListingZone>,
    moved: Mutex<Option<Vec<Move>>>,
}

#[async_trait]
impl BackfillStore for BackfillStoreStub {
    async fn listings_on_zone(&self, _: &str) -> Result<Vec<ListingZone>, Error> {
        Ok(self.listings.clone())
    }

    async fn move_listings(&self, _: &str, moves: &[Move]) -> Result<Vec<Uuid>, Error> {
        *self.moved.lock().unwrap() = Some(moves.to_vec());
        Ok(moves.iter().map(|moved| moved.listing.id).collect())
    }
}

fn backfill_fixture() -> (TimeZoneBackfillService, Arc<BackfillStoreStub>) {
    let listing = |latitude, has_arrival_guide| ListingZone {
        id: Uuid::new_v4(),
        latitude,
        has_arrival_guide,
        ..ListingZone::default()
    };
    let store = Arc::new(BackfillStoreStub {
        listings: vec![
            listing(1.0, false),
            listing(1.0, true),
            listing(2.0, false),
            listing(3.0, false),
        ],
        moved: Mutex::new(None),
    });
    (
        TimeZoneBackfillService::new(Arc::new(LocatorStub), store.clone()),
        store,
    )
}

#[tokio::test]
async fn preview_sorts_listings_and_writes_nothing() {
    let (service, store) = backfill_fixture();
    let report = service.preview().await.unwrap();
    assert_eq!(
        (
            report.checked,
            report.ready.len(),
            report.host_must_check.len(),
            report.unsupported.len()
        ),
        (4, 1, 1, 1)
    );
    assert!(store.moved.lock().unwrap().is_none());
    assert!(report.changed.is_empty());
}

#[tokio::test]
async fn apply_leaves_listings_whose_host_saved_a_guide() {
    let (service, store) = backfill_fixture();
    let report = service.apply().await.unwrap();
    let moved = store.moved.lock().unwrap().clone().unwrap();
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].listing.id, store.listings[0].id);
    assert_eq!(report.changed.len(), 1);
}

#[test]
fn zone_at_gives_the_supported_zone_for_an_address() {
    let service = TimeZoneService::new();
    let cases = [
        ("Santa Monica", 34.0119, -118.4965, "America/Los_Angeles"),
        ("New York", 40.7128, -74.0060, "America/New_York"),
        ("Detroit", 42.3314, -83.0458, "America/New_York"),
        ("Indianapolis", 39.7684, -86.1581, "America/New_York"),
        ("Chicago", 41.8781, -87.6298, "America/Chicago"),
        (
            "Pensacola in the Florida panhandle",
            30.4213,
            -87.2169,
            "America/Chicago",
        ),
        ("Denver", 39.7392, -104.9903, "America/Denver"),
        (
            "El Paso in west Texas",
            31.7619,
            -106.4850,
            "America/Denver",
        ),
        ("Boise", 43.6150, -116.2023, "America/Denver"),
        (
            "Window Rock on Navajo daylight time",
            35.6806,
            -109.0526,
            "America/Denver",
        ),
        ("Phoenix", 33.4484, -112.0740, "America/Phoenix"),
        ("Juneau", 58.3019, -134.4197, "America/Anchorage"),
        ("Honolulu", 21.3069, -157.8583, "Pacific/Honolulu"),
    ];
    for (place, latitude, longitude, want) in cases {
        assert_eq!(
            service.zone_at(latitude, longitude).as_deref(),
            Some(want),
            "{place}"
        );
    }
}

#[test]
fn zone_at_matches_the_previous_server_beside_borders_that_newer_map_data_moved() {
    let service = TimeZoneService::new();
    let cases = [
        (47.975485, -89.5086377, "America/New_York"),
        (34.6342029, -85.5369127, "America/New_York"),
        (34.9842257, -85.5681802, "America/Chicago"),
        (40.2154369, -101.3250632, "America/Chicago"),
        (40.0080027, -101.3225638, "America/Denver"),
        (45.5040689, -67.4703889, "America/New_York"),
    ];
    for (case, (latitude, longitude, want)) in cases.into_iter().enumerate() {
        assert_eq!(
            service.zone_at(latitude, longitude).as_deref(),
            Some(want),
            "case {case}"
        );
    }
}

#[test]
fn zone_at_knows_nothing_outside_the_us() {
    let service = TimeZoneService::new();
    for (place, latitude, longitude) in [
        ("London", 51.5072, -0.1276),
        ("Toronto", 43.6532, -79.3832),
        ("open ocean", 0.0, 0.0),
    ] {
        assert_eq!(service.zone_at(latitude, longitude), None, "{place}");
    }
}

async fn eastern_listing_in_santa_monica(app: &PgPool) -> Listing {
    let host_id = testing::signed_up_account(app).await;
    ListingService::new(Arc::new(PostgresListingStore::new(app.clone())))
        .create_listing(
            host_id,
            CreateListingInput {
                title: "Zone House".to_owned(),
                description: "A listing created before time zones followed the address.".to_owned(),
                address: Address {
                    line1: testing::unique_street_code(),
                    city: "Santa Monica".to_owned(),
                    region: "CA".to_owned(),
                    country_code: "US".to_owned(),
                    latitude: 34.0119,
                    longitude: -118.4965,
                    ..Address::default()
                },
                listing_type: ListingType::ENTIRE_PLACE,
                property_type: PropertyType::HOUSE,
                max_guests: 2,
                minimum_age_to_book: 21,
                bedrooms: 1,
                beds: 1,
                bathrooms: 1.0,
                ..CreateListingInput::default()
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn the_database_admin_moves_only_listings_without_an_arrival_guide() {
    let (Some(app), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let untouched = eastern_listing_in_santa_monica(&app).await;
    let guided = eastern_listing_in_santa_monica(&app).await;
    PostgresStayStore::new(app.clone())
        .save_guide(
            guided.host_id,
            guided.id,
            &GuideInput {
                schedule: Schedule {
                    check_in_time: "16:00".to_owned(),
                    check_out_time: "11:00".to_owned(),
                    time_zone: stays::DEFAULT_TIME_ZONE.to_owned(),
                },
                details: ArrivalDetails {
                    entry_instructions: "Lockbox".to_owned(),
                    ..ArrivalDetails::default()
                },
            },
            Utc::now(),
        )
        .await
        .unwrap();
    let service = TimeZoneBackfillService::new(
        Arc::new(TimeZoneService::new()),
        Arc::new(PostgresTimeZoneStore::new(admin.clone())),
    );

    let report = service.apply().await.unwrap();

    assert!(report.changed.contains(&untouched.id));
    assert!(!report.changed.contains(&guided.id));
    for (id, want) in [
        (untouched.id, "America/Los_Angeles"),
        (guided.id, stays::DEFAULT_TIME_ZONE),
    ] {
        let zone: String = sqlx::query_scalar("SELECT time_zone FROM app.listings WHERE id = $1")
            .bind(id)
            .fetch_one(&admin)
            .await
            .unwrap();
        assert_eq!(zone, want);
    }
    let again = service.apply().await.unwrap();
    assert!(!again.changed.contains(&untouched.id));
}

#[tokio::test]
async fn a_role_bound_by_row_security_is_refused_instead_of_seeing_no_listings() {
    let Some(app) = testing::pool().await else {
        return;
    };
    let outcome = PostgresTimeZoneStore::new(app)
        .listings_on_zone(stays::DEFAULT_TIME_ZONE)
        .await;
    assert!(matches!(outcome, Err(Error::NotDatabaseAdmin)));
}

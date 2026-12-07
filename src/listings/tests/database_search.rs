use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use serde_json::Value;
use uuid::Uuid;

use super::super::*;
use super::database::Fixture;
use super::stubs::valid_create_input;
use crate::destinations::{DestinationService, EmbeddedCatalog, PostgresDestinationStore};
use crate::testing;

const HOMES: [(&str, &str, &str, f64, f64, i64); 7] = [
    (
        "Skyline Pool Lodge",
        "Gatlinburg",
        "Tennessee",
        35.77,
        -83.36,
        8,
    ),
    (
        "Splash Mountain Pool Cabin",
        "Sevierville",
        "Tennessee",
        35.9,
        -83.63,
        10,
    ),
    (
        "Friends Smoky Mountain Retreat",
        "Cosby",
        "Tennessee",
        35.8,
        -83.27,
        6,
    ),
    (
        "Creekside Escape",
        "Sevier County",
        "Tennessee",
        35.76,
        -83.66,
        4,
    ),
    (
        "The Charming Pines Hideaway",
        "Southern Pines",
        "North Carolina",
        35.21,
        -79.39,
        6,
    ),
    ("Cowboy Inn", "Tulsa", "Oklahoma", 36.04, -95.9, 4),
    (
        "Precise Hollow",
        "Precise Hollow",
        "Oklahoma",
        36.1712,
        -95.3617,
        4,
    ),
];

async fn answer(api: &Arc<ListingApi>, query: &str) -> Value {
    let response = search(State(api.clone()), RawQuery(Some(query.to_owned()))).await;
    assert_eq!(response.status(), StatusCode::OK, "{query}");
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    serde_json::from_slice(&bytes).expect("json")
}

fn found(body: &Value) -> Vec<Uuid> {
    let ids: Vec<Uuid> = body["listings"]
        .as_array()
        .expect("listings")
        .iter()
        .map(|listing| {
            listing["id"]
                .as_str()
                .and_then(|id| id.parse().ok())
                .expect("id")
        })
        .collect();
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "a listing was returned twice");
    ids
}

#[tokio::test]
async fn a_smokey_mountains_search_finds_the_smokies_homes() {
    let (Some(fixture), Some(admin)) = (Fixture::new().await, testing::superuser_pool().await)
    else {
        return;
    };
    let host_id = fixture.signed_up_host().await;
    let guest_id = fixture.signed_up_host().await;
    let run = testing::unique_street_code();
    let mut ids: HashMap<&str, Uuid> = HashMap::new();
    for ((title, city, region, latitude, longitude, guests), letter) in HOMES.into_iter().zip('a'..)
    {
        let mut input = valid_create_input();
        input.title = format!("{title} {run}");
        input.address = Address {
            line1: format!("{city} Way {run}{letter}"),
            city: city.to_owned(),
            region: region.to_owned(),
            country_code: "US".to_owned(),
            latitude,
            longitude,
            ..Address::default()
        };
        input.property_type = PropertyType::CABIN;
        input.max_guests = guests;
        input.amenities = vec![Amenity::WIFI];
        input.rules = None;
        let created = fixture
            .service
            .create_listing(host_id, input)
            .await
            .expect("create");
        sqlx::query("UPDATE app.listings SET status = 'published', nightly_price_cents = 15000, published_at = now() WHERE id = $1")
            .bind(created.id)
            .execute(&admin)
            .await
            .expect("publish");
        ids.insert(city, created.id);
    }
    let smokies = ["Gatlinburg", "Sevierville", "Cosby", "Sevier County"].map(|city| ids[city]);

    let catalog = EmbeddedCatalog::new().expect("catalog");
    let resolver = Arc::new(DestinationService::new(
        Arc::new(catalog),
        Arc::new(PostgresDestinationStore::new(fixture.pool.clone())),
        None,
    ));
    let store = Arc::new(fixture.store.clone());
    let public = PublicListingService::new(store.clone(), None).with_searcher(store);
    let api = Arc::new(ListingApi::new().with_search(Arc::new(public), resolver.clone(), resolver));
    let require_smokies = |body: &Value| {
        let seen = found(body);
        for id in smokies {
            assert!(seen.contains(&id), "a Smokies home is missing");
        }
        for city in ["Southern Pines", "Tulsa"] {
            assert!(!seen.contains(&ids[city]), "{city} returned");
        }
    };

    for text in [
        "Smokey+Mountains",
        "Smoky+Mountains",
        "The+Smokies",
        "Great+Smoky+Mountains+National+Park",
        "smokey+mountians",
    ] {
        let body = answer(&api, &format!("q={text}")).await;
        assert_eq!(body["status"], "ok", "{text}");
        assert_eq!(body["destination"]["id"], "great-smoky-mountains");
        require_smokies(&body);
    }

    let body = answer(&api, "q=Gatlinburg%2C+TN").await;
    let order = found(&body);
    let place = |city: &str| order.iter().position(|id| *id == ids[city]);
    assert_eq!(body["status"], "ok");
    assert!(place("Gatlinburg").unwrap_or(0) <= place("Sevierville").unwrap_or(0));
    assert_eq!(place("Southern Pines"), None);

    require_smokies(&answer(&api, "q=Tennessee").await);

    let body = answer(&api, "q=Smokey+Mountains&guests=12").await;
    assert_eq!(body["status"], "too_many_guests");
    assert!(found(&body).is_empty());
    assert!(body["counts"]["in_area"].as_i64() >= Some(4));

    sqlx::query("INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on) VALUES ($1,$2,$3,'confirmed','2027-02-05','2027-02-08')")
        .bind(Uuid::new_v4())
        .bind(ids["Cosby"])
        .bind(guest_id)
        .execute(&admin)
        .await
        .expect("booking");
    let during = answer(
        &api,
        "q=Smokey+Mountains&check_in=2027-02-06&check_out=2027-02-09",
    )
    .await;
    assert!(!found(&during).contains(&ids["Cosby"]));
    assert!(found(&during).contains(&ids["Gatlinburg"]));
    assert!(during["counts"]["matching"].as_i64() < during["counts"]["in_area"].as_i64());
    let after = answer(
        &api,
        "q=Smokey+Mountains&check_in=2027-02-08&check_out=2027-02-10",
    )
    .await;
    assert!(found(&after).contains(&ids["Cosby"]));

    let seen = found(&answer(&api, "bbox=-83.70%2C35.70%2C-83.50%2C35.95").await);
    assert!(seen.contains(&ids["Sevierville"]) && seen.contains(&ids["Sevier County"]));
    assert!(!seen.contains(&ids["Cosby"]) && !seen.contains(&ids["Gatlinburg"]));

    let exact = answer(&api, "bbox=-95.3620%2C36.1710%2C-95.3615%2C36.1715").await;
    assert!(!found(&exact).contains(&ids["Precise Hollow"]));
    let rounded = answer(&api, "bbox=-95.3650%2C36.1650%2C-95.3550%2C36.1750").await;
    assert!(found(&rounded).contains(&ids["Precise Hollow"]));
    let town = answer(&api, "q=Precise+Hollow").await;
    assert_eq!(
        town["destination"]["center"],
        serde_json::json!({ "lat": 36.17, "lon": -95.36 })
    );

    let empty = answer(&api, "q=Yosemite").await;
    assert_eq!(empty["status"], "no_listings_in_area");
    assert!(empty["destination"]["bounds"].is_object());

    let unknown = answer(&api, "q=Smoky+Mountain+Railroad+Depot").await;
    assert_eq!(unknown["status"], "unknown_destination");

    let body = answer(&api, "q=Gatlinburg").await;
    for listing in body["listings"].as_array().expect("listings") {
        for axis in ["latitude", "longitude"] {
            let value = listing["location"][axis].as_f64().expect("coordinate");
            assert!((value * 100.0 - (value * 100.0).round()).abs() <= 1e-6);
        }
    }
}

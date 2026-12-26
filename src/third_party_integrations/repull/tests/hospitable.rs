use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::to_bytes;
use axum::extract::State;
use axum::response::Response;
use serde_json::{Value, json};
use sqlx::PgPool;
use sqlx::postgres::PgPoolOptions;

use super::*;
use crate::listings::{BoxError, ListingService, ListingType, PostgresListingStore, PropertyType};
use crate::pricing::PostgresPricingStore;
use crate::testing;
use crate::third_party_integrations::pms::{ImportService, PhotoFetcher};
use crate::third_party_integrations::repull::fake_repull::{FakeConnection, FakeNight, FakePlace};

pub(super) const WEB_URL: &str = "https://app.pretend.test";

pub(super) struct NoPhotos;

#[async_trait]
impl PhotoFetcher for NoPhotos {
    async fn fetch(&self, _: &str) -> Result<(Vec<u8>, String), BoxError> {
        Err("photos are not fetched in these tests".into())
    }
}

pub(super) fn open_nights(price: f64) -> BTreeMap<NaiveDate, FakeNight> {
    (0..365)
        .map(|step| (day(step), FakeNight { open: true, price }))
        .collect()
}

pub(super) fn hospitable_listing(name: &str, currency: &'static str) -> (FakePlace, Value) {
    let place = FakePlace {
        name: name.to_owned(),
        active: true,
        currency,
        checks_dates: true,
        nights: open_nights(189.0),
    };
    let sheet = json!({
        "publicName": format!("{name} by the Lake"),
        "address": {
            "street": "ignored street",
            "line1": format!("12 Shore Road {}", testing::unique_street_code()),
            "line2": "Unit 2",
            "city": "Bend",
            "state": "OR",
            "postalCode": "97701",
            "countryCode": "us"
        },
        "latitude": "44.0582",
        "longitude": "-121.3153",
        "thumbnailUrl": "https://photos.pretend.test/cover.jpg",
        "content": {
            "name": null,
            "summary": "Short.",
            "description": "A bright cabin with a deck over the water and a wood stove."
        },
        "details": {
            "propertyType": "cabin",
            "propertyTypeCategory": "house",
            "roomTypeCategory": "entire_home",
            "bedrooms": 2,
            "bathrooms": "1.5",
            "beds": 3,
            "personCapacity": 5
        },
        "pricing": { "currency": currency, "basePrice": 189.0 },
        "photos": [
            { "url": "https://photos.pretend.test/2.jpg", "sortOrder": 2 },
            { "url": "https://photos.pretend.test/1.jpg", "sortOrder": 1 }
        ]
    });
    (place, sheet)
}

pub(super) fn importer_on(pool: &PgPool, link: Arc<Link>) -> ConnectService {
    let listings = Arc::new(PostgresListingStore::new(pool.clone()));
    let connections =
        Arc::new(crate::third_party_integrations::pms::PostgresConnectionStore::new(pool.clone()));
    let drafts = ImportService::new(
        HashMap::new(),
        listings.clone(),
        Arc::new(ListingService::new(listings.clone()).with_media(listings, None)),
        Arc::new(NoPhotos),
    )
    .with_connections(connections.clone())
    .with_links(connections)
    .with_background(|_| {});
    let prices = Arc::new(PostgresPricingStore::new(pool.clone()));
    let syncer = Arc::new(Syncer::new(link.clone(), prices));
    ConnectService::new(link, syncer, Arc::new(drafts), WEB_URL).expect("a safe web address")
}

pub(super) async fn answered(response: Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

pub(super) fn without_database(fake: &FakeRepull, hosts: &str) -> State<Arc<ConnectService>> {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .expect("lazy pool");
    let link = Arc::new(Link::from_lookup(lookup("true", KEY, hosts, &fake.url), &pool).unwrap());
    State(Arc::new(importer_on(&pool, link)))
}

pub(super) fn connected_at_repull(fake: &FakeRepull, provider: &'static str) -> String {
    let mut world = fake.world();
    let account_id = format!("9{:04}", world.connections.len());
    world.connections.push(FakeConnection {
        provider,
        account_id,
        imported: false,
        created_at: Utc::now(),
    });
    world.connections.len().to_string()
}

pub(super) fn state_of(fake: &FakeRepull) -> String {
    fake.world()
        .calls
        .iter()
        .rev()
        .find_map(|(_, body)| body["state"].as_str().map(str::to_owned))
        .expect("a state was sent to Repull")
}

pub(super) fn calls(fake: &FakeRepull) -> Vec<String> {
    fake.world()
        .calls
        .iter()
        .map(|(call, _)| call.clone())
        .collect()
}

async fn connected_handle(client: &Client) -> String {
    let connection = client.connect_hospitable(HOSPITABLE_TOKEN).await.unwrap();
    assert_eq!(
        client
            .import_listings(&connection.connection_id)
            .await
            .unwrap(),
        ImportStart::Started
    );
    connection.connection_id
}

#[tokio::test]
async fn only_the_places_of_the_new_connection_are_listed() {
    let fake = FakeRepull::start().await;
    fake.world().hospitable_listings = vec![hospitable_listing("Cabin", "USD")];
    let client = client_of(&fake);
    let elsewhere = client.create_listing(&cabin()).await.unwrap();
    let handle = connected_handle(&client).await;

    let found = client.connection_places(&handle).await.unwrap();

    assert!(!found.importing);
    assert_eq!(found.places.len(), 1);
    assert_ne!(found.places[0].id, elsewhere);
    assert_eq!(found.places[0].name, "Cabin");
    assert_eq!(found.places[0].currency, "USD");
    assert_eq!(client.active_properties().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_place_comes_with_everything_a_draft_needs() {
    let fake = FakeRepull::start().await;
    fake.world().hospitable_listings = vec![hospitable_listing("Cabin", "USD")];
    let client = client_of(&fake);
    let handle = connected_handle(&client).await;
    let place_id = client.connection_places(&handle).await.unwrap().places[0].id;

    let property = client.place_sheet(place_id).await.unwrap();

    assert_eq!(property.id, place_id.to_string());
    assert_eq!(property.title, "Cabin by the Lake");
    assert_eq!(
        property.description,
        "A bright cabin with a deck over the water and a wood stove."
    );
    assert!(property.address.line1.starts_with("12 Shore Road "));
    assert_eq!(property.address.line2, "Unit 2");
    assert_eq!(property.address.city, "Bend");
    assert_eq!(property.address.region, "OR");
    assert_eq!(property.address.postal_code, "97701");
    assert_eq!(property.address.country_code, "us");
    assert_eq!(property.address.latitude, 44.0582);
    assert_eq!(property.address.longitude, -121.3153);
    assert_eq!(property.listing_type, ListingType::ENTIRE_PLACE);
    assert_eq!(property.property_type, PropertyType::CABIN);
    assert_eq!(
        (property.max_guests, property.bedrooms, property.beds),
        (5, 2, 3)
    );
    assert_eq!(property.bathrooms, 1.5);
    assert_eq!(property.nightly_cents, 18_900);
    assert_eq!(property.currency, "USD");
    assert_eq!(
        property.photo_urls,
        [
            "https://photos.pretend.test/1.jpg",
            "https://photos.pretend.test/2.jpg"
        ]
    );
}

#[tokio::test]
async fn a_place_with_little_detail_falls_back_to_what_it_has() {
    let fake = FakeRepull::start().await;
    let (place, _) = hospitable_listing("Loft", "USD");
    let sparse = json!({
        "publicName": null,
        "thumbnailUrl": "https://photos.pretend.test/cover.jpg",
        "content": null,
        "details": { "propertyType": null, "propertyTypeCategory": "house", "bathrooms": null },
        "pricing": null,
        "photos": []
    });
    fake.world().hospitable_listings = vec![(place, sparse)];
    let client = client_of(&fake);
    let handle = connected_handle(&client).await;
    let place_id = client.connection_places(&handle).await.unwrap().places[0].id;

    let property = client.place_sheet(place_id).await.unwrap();

    assert_eq!(property.title, "Loft");
    assert_eq!(property.description, "");
    assert_eq!(property.property_type, PropertyType::HOUSE);
    assert_eq!(property.listing_type, ListingType::default());
    assert_eq!(property.bathrooms, 0.0);
    assert_eq!(property.nightly_cents, 0);
    assert_eq!(property.currency, "USD");
    assert_eq!(
        property.photo_urls,
        ["https://photos.pretend.test/cover.jpg"]
    );
}

#[tokio::test]
async fn a_running_import_is_reported_until_its_places_arrive() {
    let fake = FakeRepull::start().await;
    {
        let mut world = fake.world();
        world.hospitable_listings = vec![hospitable_listing("Cabin", "USD")];
        world.import_reads_before_done = 1;
    }
    let client = client_of(&fake);
    let handle = connected_handle(&client).await;

    let early = client.connection_places(&handle).await.unwrap();
    let later = client.connection_places(&handle).await.unwrap();

    assert!(early.importing);
    assert!(early.places.is_empty());
    assert!(!later.importing);
    assert_eq!(later.places.len(), 1);
}

#[tokio::test]
async fn an_oddly_written_connection_is_never_asked_about() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    for odd in ["", "hospitable:1/../2", "hospitable:1?account=x"] {
        let refused = client.connection_places(odd).await;
        assert!(
            matches!(refused, Err(Error::NotFound)),
            "{odd}: {refused:?}"
        );
    }
    assert!(calls(&fake).is_empty());
}

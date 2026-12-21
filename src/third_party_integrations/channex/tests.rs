use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::extract::Request;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use chrono::{DateTime, NaiveDate, Utc};
use serde_json::{Value, json};
use uuid::Uuid;

use super::super::signed_hooks::{self, Rejection};
use super::client::decimal_cents;
use super::*;

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    api_key: String,
    body: Value,
}

struct FakeChannex {
    address: String,
    seen: Arc<Mutex<Vec<Seen>>>,
}

const PROPERTY: &str = "716305c4-561a-4561-a187-7f5b8aeb5920";
const ROOM: &str = "994d1375-dbbd-4072-8724-b2ab32ce781b";
const RATE: &str = "bab451e7-9ab1-4cc4-aa16-107bf7bbabb2";
const REVISION: &str = "03dd7198-c5b7-493c-a889-74d0c2211de7";
const OTHER_REVISION: &str = "13dd7198-c5b7-493c-a889-74d0c2211de7";

fn revision_json(id: &str, property: &str) -> Value {
    json!({
        "type": "booking_revision",
        "id": id,
        "attributes": {
            "id": id,
            "property_id": property,
            "booking_id": "cfa33f3b-bd32-4b90-8ef9-bde2bfe986cd",
            "unique_id": "BDC-9996013801",
            "ota_reservation_code": "9996013801",
            "ota_name": "Booking.com",
            "status": "new",
            "arrival_date": "2027-04-26",
            "departure_date": "2027-04-28",
            "amount": "420.50",
            "currency": "usd",
            "occupancy": { "adults": 2, "children": 1, "infants": 0 },
            "customer": { "name": "User", "surname": "Channex", "mail": "user@channex.io" },
            "guarantee": { "card_number": "411111******1111" }
        }
    })
}

fn staging(seen: &Seen) -> (u16, Value) {
    let created = |id: &str, kind: &str| {
        (
            201,
            json!({ "data": { "type": kind, "id": id, "attributes": { "id": id } } }),
        )
    };
    match (seen.method.as_str(), seen.path.as_str()) {
        ("POST", "/api/v1/properties") => created(PROPERTY, "property"),
        ("POST", "/api/v1/room_types") => created(ROOM, "room_type"),
        ("POST", "/api/v1/rate_plans") => created(RATE, "rate_plan"),
        ("POST", "/api/v1/availability" | "/api/v1/restrictions") => (
            200,
            json!({ "data": [{ "id": "task", "type": "task" }], "meta": { "message": "Success", "warnings": [] } }),
        ),
        ("GET", "/api/v1/booking_revisions/feed") => (
            200,
            json!({ "meta": { "total": 2 }, "data": [
                revision_json(REVISION, PROPERTY),
                revision_json(OTHER_REVISION, "00000000-0000-0000-0000-000000000000"),
            ] }),
        ),
        ("GET", path) if path.starts_with("/api/v1/booking_revisions/") => {
            let id = path.trim_start_matches("/api/v1/booking_revisions/");
            (200, json!({ "data": revision_json(id, PROPERTY) }))
        }
        ("POST", path) if path.ends_with("/ack") => {
            (200, json!({ "meta": { "message": "Success" } }))
        }
        _ => (404, json!({ "errors": { "code": "resource_not_found" } })),
    }
}

impl FakeChannex {
    async fn start(answer: fn(&Seen) -> (u16, Value)) -> Self {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let app = Router::new().fallback(move |request: Request| {
            let log = log.clone();
            async move {
                let (parts, body) = request.into_parts();
                let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
                let entry = Seen {
                    method: parts.method.to_string(),
                    path: parts.uri.path().to_owned(),
                    api_key: parts
                        .headers
                        .get("user-api-key")
                        .and_then(|value| value.to_str().ok())
                        .unwrap_or("")
                        .to_owned(),
                    body: serde_json::from_slice(&bytes).unwrap_or_default(),
                };
                let (status, reply) = answer(&entry);
                log.lock().unwrap().push(entry);
                (
                    StatusCode::from_u16(status).unwrap(),
                    [("content-type", "application/json")],
                    reply.to_string(),
                )
                    .into_response()
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { address, seen }
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }

    fn paths(&self) -> Vec<String> {
        self.seen()
            .into_iter()
            .map(|seen| format!("{} {}", seen.method, seen.path))
            .collect()
    }

    fn client(&self) -> ChannexClient {
        ChannexClient::new(&self.address, "staging-key")
    }
}

#[derive(Default)]
struct Store {
    links: Mutex<HashMap<(Uuid, Uuid), ChannelProperty>>,
    revisions: Mutex<Vec<Revision>>,
}

#[async_trait]
impl ChannelStore for Store {
    async fn property_for(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<ChannelProperty>, Error> {
        Ok(self
            .links
            .lock()
            .unwrap()
            .get(&(host_id, listing_id))
            .cloned())
    }

    async fn link(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        property: &ChannelProperty,
    ) -> Result<(), Error> {
        self.links
            .lock()
            .unwrap()
            .insert((host_id, listing_id), property.clone());
        Ok(())
    }

    async fn record(&self, revision: &Revision) -> Result<bool, Error> {
        let known = self
            .links
            .lock()
            .unwrap()
            .values()
            .any(|property| property.property_id == revision.property_id);
        if known {
            self.revisions.lock().unwrap().push(revision.clone());
        }
        Ok(known)
    }
}

struct FixedListing(ListingFacts);

#[async_trait]
impl Listings for FixedListing {
    async fn facts(&self, _: Uuid, _: Uuid) -> Result<ListingFacts, Error> {
        Ok(self.0.clone())
    }
}

const WEBHOOK_SECRET: &str = "channex-signing-secret";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_798_761_600, 0).unwrap()
}

fn cabin(nightly_cents: i64) -> ListingFacts {
    ListingFacts {
        title: "Cedar cabin".to_owned(),
        city: "Bend".to_owned(),
        country_code: "us".to_owned(),
        time_zone: "America/Los_Angeles".to_owned(),
        max_guests: 4,
        nightly_cents,
    }
}

fn service(channex: &FakeChannex, store: Arc<Store>, nightly_cents: i64) -> ChannelService {
    let mut service = ChannelService::new(
        Arc::new(channex.client()),
        store,
        Arc::new(FixedListing(cabin(nightly_cents))),
        WEBHOOK_SECRET,
    );
    service.set_clock(now);
    service
}

#[tokio::test]
async fn listing_a_place_builds_one_property_room_and_rate_then_opens_a_year() {
    let channex = FakeChannex::start(staging).await;
    let store = Arc::new(Store::default());
    let channels = service(&channex, store.clone(), 15_000);
    let host = Uuid::new_v4();
    let listing = Uuid::new_v4();
    let property = channels.connect(host, listing).await.unwrap();
    assert_eq!(property.property_id, PROPERTY);
    assert_eq!(property.room_type_id, ROOM);
    assert_eq!(property.rate_plan_id, RATE);
    assert_eq!(
        channex.paths(),
        [
            "POST /api/v1/properties",
            "POST /api/v1/room_types",
            "POST /api/v1/rate_plans",
            "POST /api/v1/restrictions",
            "POST /api/v1/availability",
        ]
    );
    let seen = channex.seen();
    assert!(seen.iter().all(|request| request.api_key == "staging-key"));
    assert_eq!(seen[0].body["property"]["currency"], "USD");
    assert_eq!(seen[0].body["property"]["country"], "US");
    assert_eq!(seen[0].body["property"]["property_type"], "apartment");
    assert_eq!(seen[1].body["room_type"]["property_id"], PROPERTY);
    assert_eq!(seen[1].body["room_type"]["count_of_rooms"], 1);
    assert_eq!(seen[1].body["room_type"]["occ_adults"], 4);
    assert_eq!(seen[2].body["rate_plan"]["room_type_id"], ROOM);
    let rate = &seen[3].body["values"][0];
    assert_eq!(rate["rate_plan_id"], RATE);
    assert_eq!(rate["rate"], "150.00");
    assert_eq!(rate["date_from"], "2027-01-01");
    assert_eq!(rate["date_to"], "2027-12-31");
    let opened = &seen[4].body["values"][0];
    assert_eq!(opened["room_type_id"], ROOM);
    assert_eq!(opened["availability"], 1);

    channels.connect(host, listing).await.unwrap();
    let created = channex
        .paths()
        .iter()
        .filter(|path| path.contains("/properties"))
        .count();
    assert_eq!(created, 1);
}

#[tokio::test]
async fn a_place_without_a_price_is_not_sent_anywhere() {
    let channex = FakeChannex::start(staging).await;
    let channels = service(&channex, Arc::new(Store::default()), 0);
    assert!(matches!(
        channels.connect(Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::PriceMissing)
    ));
    assert!(channex.seen().is_empty());
}

#[tokio::test]
async fn closing_dates_sends_zero_availability_for_a_linked_place_only() {
    let channex = FakeChannex::start(staging).await;
    let store = Arc::new(Store::default());
    let channels = service(&channex, store.clone(), 15_000);
    let host = Uuid::new_v4();
    let listing = Uuid::new_v4();
    let from = NaiveDate::from_ymd_opt(2027, 2, 1).unwrap();
    let to = NaiveDate::from_ymd_opt(2027, 2, 3).unwrap();
    assert!(
        !channels
            .set_open(host, listing, from, to, false)
            .await
            .unwrap()
    );
    assert!(channex.seen().is_empty());
    channels.connect(host, listing).await.unwrap();
    assert!(
        channels
            .set_open(host, listing, from, to, false)
            .await
            .unwrap()
    );
    let closed = channex.seen().pop().unwrap();
    assert_eq!(closed.path, "/api/v1/availability");
    assert_eq!(closed.body["values"][0]["availability"], 0);
    assert_eq!(closed.body["values"][0]["date_from"], "2027-02-01");
}

fn booking_event(revision_id: &str) -> Vec<u8> {
    json!({
        "event": "booking",
        "payload": {
            "booking_id": "cfa33f3b-bd32-4b90-8ef9-bde2bfe986cd",
            "property_id": PROPERTY,
            "revision_id": revision_id
        },
        "property_id": PROPERTY,
        "user_id": null,
        "timestamp": "2027-01-01T00:00:00.0000Z"
    })
    .to_string()
    .into_bytes()
}

fn signature(body: &[u8]) -> String {
    signed_hooks::sign(WEBHOOK_SECRET.as_bytes(), "1798761600", body)
}

async fn linked(channex: &FakeChannex) -> (ChannelService, Arc<Store>) {
    let store = Arc::new(Store::default());
    let channels = service(channex, store.clone(), 15_000);
    channels
        .connect(Uuid::new_v4(), Uuid::new_v4())
        .await
        .unwrap();
    (channels, store)
}

#[tokio::test]
async fn a_signed_booking_event_pulls_records_and_acknowledges_the_revision() {
    let channex = FakeChannex::start(staging).await;
    let (channels, store) = linked(&channex).await;
    let body = booking_event(REVISION);
    let delivery = channels
        .receive("1798761600", [signature(&body).as_str()], &body)
        .await;
    assert_eq!(delivery, Delivery::Recorded);
    let recorded = store.revisions.lock().unwrap()[0].clone();
    assert_eq!(recorded.id, REVISION);
    assert_eq!(recorded.status, RevisionStatus::New);
    assert_eq!(recorded.amount_cents, 42_050);
    assert_eq!(recorded.currency, "USD");
    assert_eq!(recorded.adults, 2);
    assert_eq!(recorded.children, 1);
    assert_eq!(recorded.channel, "Booking.com");
    let paths = channex.paths();
    assert!(paths.contains(&format!("GET /api/v1/booking_revisions/{REVISION}")));
    assert_eq!(
        paths.last().unwrap(),
        &format!("POST /api/v1/booking_revisions/{REVISION}/ack")
    );
}

#[tokio::test]
async fn a_forged_or_old_booking_event_never_reaches_channex() {
    let channex = FakeChannex::start(staging).await;
    let (channels, store) = linked(&channex).await;
    let before = channex.seen().len();
    let body = booking_event(REVISION);
    assert_eq!(
        channels.receive("1798761600", ["deadbeef"], &body).await,
        Delivery::Rejected(Rejection::Forged)
    );
    let old = signed_hooks::sign(WEBHOOK_SECRET.as_bytes(), "1798700000", &body);
    assert_eq!(
        channels.receive("1798700000", [old.as_str()], &body).await,
        Delivery::Rejected(Rejection::Stale)
    );
    assert_eq!(channex.seen().len(), before);
    assert!(store.revisions.lock().unwrap().is_empty());
}

#[tokio::test]
async fn other_events_are_accepted_and_ignored() {
    let channex = FakeChannex::start(staging).await;
    let (channels, _) = linked(&channex).await;
    let before = channex.seen().len();
    let body =
        br#"{"event":"ari","payload":[],"property_id":"716305c4-561a-4561-a187-7f5b8aeb5920"}"#;
    assert_eq!(
        channels
            .receive("1798761600", [signature(body).as_str()], body)
            .await,
        Delivery::Ignored
    );
    assert_eq!(channex.seen().len(), before);
}

#[tokio::test]
async fn the_feed_acknowledges_only_bookings_for_places_we_list() {
    let channex = FakeChannex::start(staging).await;
    let (channels, store) = linked(&channex).await;
    assert_eq!(channels.sync_feed().await.unwrap(), 1);
    assert_eq!(store.revisions.lock().unwrap().len(), 1);
    let acknowledged: Vec<String> = channex
        .paths()
        .into_iter()
        .filter(|path| path.ends_with("/ack"))
        .collect();
    assert_eq!(
        acknowledged,
        [format!("POST /api/v1/booking_revisions/{REVISION}/ack")]
    );
}

#[tokio::test]
async fn a_refused_key_and_a_validation_error_are_reported() {
    let refused =
        FakeChannex::start(|_| (401, json!({ "errors": { "code": "unauthorized" } }))).await;
    assert!(matches!(
        refused.client().create_property(&cabin(100)).await,
        Err(Error::Refused)
    ));
    let invalid = FakeChannex::start(|_| {
        (
            422,
            json!({ "errors": { "code": "validation_error", "details": { "title": ["can't be blank"] } } }),
        )
    })
    .await;
    let Err(Error::Invalid(detail)) = invalid.client().create_property(&cabin(100)).await else {
        panic!("expected a validation error");
    };
    assert!(detail.contains("can't be blank"));
}

#[tokio::test]
async fn revision_ids_are_never_put_into_a_path_unchecked() {
    let channex = FakeChannex::start(staging).await;
    assert!(matches!(
        channex.client().revision("../properties").await,
        Err(Error::NotFound)
    ));
    assert!(channex.seen().is_empty());
}

#[test]
fn decimal_amounts_become_whole_cents() {
    assert_eq!(decimal_cents(&json!("200.00")), Some(20_000));
    assert_eq!(decimal_cents(&json!("200.5")), Some(20_050));
    assert_eq!(decimal_cents(&json!("200")), Some(20_000));
    assert_eq!(decimal_cents(&json!(200)), Some(20_000));
    assert_eq!(decimal_cents(&json!("0.07")), Some(7));
    assert_eq!(decimal_cents(&json!("-1.00")), None);
    assert_eq!(decimal_cents(&json!("1.005")), None);
    assert_eq!(decimal_cents(&json!("1e3")), None);
    assert_eq!(decimal_cents(&json!(null)), None);
}

#[test]
fn settings_default_to_staging_and_need_both_secrets() {
    let lookup = |values: &'static [(&'static str, &'static str)]| {
        move |key: &str| {
            values
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| (*value).to_owned())
                .unwrap_or_default()
        }
    };
    assert_eq!(settings_from_lookup(lookup(&[])).unwrap(), None);
    assert!(settings_from_lookup(lookup(&[("CHANNEX_API_KEY", "key")])).is_err());
    let settings = settings_from_lookup(lookup(&[
        ("CHANNEX_API_KEY", "key"),
        ("CHANNEX_WEBHOOK_SECRET", "secret"),
    ]))
    .unwrap()
    .unwrap();
    assert_eq!(settings.address, STAGING_ADDRESS);
    assert!(!format!("{settings:?}").contains("key\""));
    assert!(
        settings_from_lookup(lookup(&[
            ("CHANNEX_API_KEY", "key"),
            ("CHANNEX_WEBHOOK_SECRET", "secret"),
            ("CHANNEX_API_URL", "http://staging.channex.io"),
        ]))
        .is_err()
    );
}

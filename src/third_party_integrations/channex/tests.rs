mod database;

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
use super::service::Held;
use super::*;

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: String,
    api_key: String,
    body: Value,
}

type Answer = fn(&Seen) -> (u16, Value);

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
            "inserted_at": "2027-01-01T11:39:50.111087",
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
    async fn start(answer: Answer) -> Self {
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
                    query: parts.uri.query().unwrap_or_default().to_owned(),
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
    nightly_cents: i64,
    links: Mutex<HashMap<(Uuid, Uuid), ChannelProperty>>,
    revisions: Mutex<Vec<Revision>>,
    holds: Mutex<Vec<(String, String)>>,
    changed: Mutex<Vec<ClaimedCalendar>>,
    finished: Mutex<Vec<(Uuid, bool)>>,
}

fn priced(nightly_cents: i64) -> Arc<Store> {
    Arc::new(Store {
        nightly_cents,
        ..Store::default()
    })
}

fn calendar(property: ChannelProperty) -> ClaimedCalendar {
    let night = |day, sellable, price_cents| Night {
        date: NaiveDate::from_ymd_opt(2027, 1, day).unwrap(),
        sellable,
        price_cents,
    };
    ClaimedCalendar {
        listing_id: Uuid::new_v4(),
        lease: Uuid::new_v4(),
        held: false,
        fingerprint: "calendar".to_owned(),
        property,
        nights: vec![
            night(1, true, Some(15_000)),
            night(2, false, Some(20_050)),
            night(3, false, None),
        ],
    }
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

    async fn hold(&self, property_id: &str, revision_id: &str) -> Result<(), Error> {
        self.holds
            .lock()
            .unwrap()
            .push((property_id.to_owned(), revision_id.to_owned()));
        Ok(())
    }

    async fn facts(&self, _: Uuid, _: Uuid) -> Result<ListingFacts, Error> {
        Ok(cabin(self.nightly_cents))
    }

    async fn claim_calendar(&self, listing_id: Uuid) -> Result<Option<ClaimedCalendar>, Error> {
        Ok(self
            .links
            .lock()
            .unwrap()
            .iter()
            .find(|((_, linked), _)| *linked == listing_id)
            .map(|(_, property)| calendar(property.clone())))
    }

    async fn claim_changed_calendars(&self, most: usize, _: usize) -> Result<Claimed, Error> {
        let mut waiting = self.changed.lock().unwrap();
        let most = most.min(waiting.len());
        let changed: Vec<_> = waiting.drain(..most).collect();
        Ok(Claimed {
            checked: changed.len(),
            changed,
        })
    }

    async fn finish_calendar(
        &self,
        calendar: &ClaimedCalendar,
        delivered: bool,
    ) -> Result<(), Error> {
        self.finished
            .lock()
            .unwrap()
            .push((calendar.listing_id, delivered));
        Ok(())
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
        managed_elsewhere: false,
    }
}

fn service(channex: &FakeChannex, store: Arc<Store>) -> ChannelService {
    let mut service = ChannelService::new(Arc::new(channex.client()), store, WEBHOOK_SECRET);
    service.set_clock(now);
    service
}

#[tokio::test]
async fn listing_a_place_builds_one_property_room_and_rate_then_sends_its_calendar() {
    let channex = FakeChannex::start(staging).await;
    let store = priced(15_000);
    let channels = service(&channex, store.clone());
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
            "GET /api/v1/booking_revisions/feed",
            &format!("POST /api/v1/booking_revisions/{REVISION}/ack"),
            "POST /api/v1/availability",
            "POST /api/v1/restrictions",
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
    let updates = &seen[0].body["property"]["settings"];
    assert_eq!(
        updates["allow_availability_autoupdate_on_modification"],
        false
    );
    assert_eq!(
        updates["allow_availability_autoupdate_on_cancellation"],
        false
    );
    assert_eq!(
        seen[5].body["values"],
        json!([
            { "property_id": PROPERTY, "room_type_id": ROOM, "date": "2027-01-01", "availability": 1 },
            { "property_id": PROPERTY, "room_type_id": ROOM, "date": "2027-01-02", "availability": 0 },
            { "property_id": PROPERTY, "room_type_id": ROOM, "date": "2027-01-03", "availability": 0 },
        ])
    );
    assert_eq!(
        seen[6].body["values"],
        json!([
            { "property_id": PROPERTY, "rate_plan_id": RATE, "date": "2027-01-01", "rate": "150.00" },
            { "property_id": PROPERTY, "rate_plan_id": RATE, "date": "2027-01-02", "rate": "200.50" },
        ])
    );
    assert!(store.finished.lock().unwrap()[0].1);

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
    let channels = service(&channex, priced(0));
    assert!(matches!(
        channels.connect(Uuid::new_v4(), Uuid::new_v4()).await,
        Err(Error::PriceMissing)
    ));
    assert!(channex.seen().is_empty());
}

fn linked_property() -> ChannelProperty {
    ChannelProperty {
        property_id: PROPERTY.to_owned(),
        room_type_id: ROOM.to_owned(),
        rate_plan_id: RATE.to_owned(),
    }
}

#[tokio::test]
async fn dates_refused_inside_a_successful_reply_count_as_not_sent() {
    let channex = FakeChannex::start(|seen| {
        if seen.method == "GET" {
            return (200, json!({ "data": [] }));
        }
        let refused = seen.body["values"][0]["property_id"] == "refused";
        let warnings = if refused {
            json!([{ "warning": { "date": ["is invalid"] } }])
        } else {
            json!([])
        };
        (200, json!({ "data": [], "meta": { "warnings": warnings } }))
    })
    .await;
    let store = priced(15_000);
    let refused = calendar(ChannelProperty {
        property_id: "refused".to_owned(),
        ..linked_property()
    });
    let accepted = calendar(linked_property());
    *store.changed.lock().unwrap() = vec![refused.clone(), accepted.clone()];
    let channels = service(&channex, store.clone());
    assert_eq!(channels.sync().await.unwrap(), 2);
    let finished = store.finished.lock().unwrap();
    assert!(finished.contains(&(refused.listing_id, false)));
    assert!(finished.contains(&(accepted.listing_id, true)));
}

#[tokio::test]
async fn every_page_of_the_feed_is_read_and_unreadable_bookings_are_named() {
    let channex = FakeChannex::start(|seen| {
        let first = seen.query.contains("page%5D=1") || seen.query.contains("page]=1");
        let page: Vec<Value> = if first {
            (0..100)
                .map(|number| revision_json(&format!("first-{number}"), PROPERTY))
                .collect()
        } else {
            let mut unreadable = revision_json("unreadable", PROPERTY);
            unreadable["attributes"]["arrival_date"] = json!("soon");
            let mut unpriced = revision_json("unpriced", PROPERTY);
            for field in ["amount", "currency", "ota_name", "inserted_at"] {
                unpriced["attributes"][field] = json!(null);
            }
            unpriced["attributes"]["occupancy"]["infants"] = json!(null);
            let mut odd = revision_json("odd", PROPERTY);
            odd["attributes"]["occupancy"]["adults"] = json!("two");
            vec![unreadable, odd, unpriced]
        };
        (200, json!({ "data": page }))
    })
    .await;
    let feed = channex.client().unacknowledged().await.unwrap();
    assert_eq!(channex.seen().len(), 2);
    assert_eq!(feed.revisions.len(), 101);
    assert_eq!(feed.revisions[100].id, "unpriced");
    assert_eq!(feed.revisions[100].amount_cents, None);
    assert_eq!(feed.revisions[100].currency, None);
    let named = |revision: &str| Unreadable {
        revision_id: revision.to_owned(),
        property_id: PROPERTY.to_owned(),
    };
    assert_eq!(feed.unreadable, [named("unreadable"), named("odd")]);
    assert!(feed.complete);
}

fn offered(channex: &FakeChannex) -> Vec<Value> {
    channex
        .seen()
        .into_iter()
        .filter(|seen| seen.path == "/api/v1/availability")
        .flat_map(|seen| seen.body["values"].as_array().unwrap().clone())
        .map(|value| value["availability"].clone())
        .collect()
}

#[tokio::test]
async fn no_night_is_opened_while_bookings_from_other_sites_may_be_missing() {
    let feeds: [Answer; 5] = [
        |seen| {
            let page = |held: usize, total: usize| {
                let data = vec![revision_json(REVISION, "elsewhere"); held];
                (200, json!({ "data": data, "meta": { "total": total } }))
            };
            match seen.method.as_str() {
                "GET" if seen.query.contains("page%5D=1") => page(100, 150),
                "GET" if seen.query.contains("page%5D=2") => page(30, 130),
                "GET" => page(0, 130),
                _ => staging(seen),
            }
        },
        |seen| match seen.method.as_str() {
            "GET" => (500, json!({})),
            _ => staging(seen),
        },
        |seen| match seen.method.as_str() {
            "GET" if seen.query.contains("page%5D=1") => (
                200,
                json!({ "data": vec![revision_json(REVISION, "elsewhere"); 100] }),
            ),
            "GET" => (500, json!({})),
            _ => staging(seen),
        },
        |seen| {
            let mut unreadable = revision_json(REVISION, PROPERTY);
            unreadable["attributes"]["arrival_date"] = json!("soon");
            match seen.method.as_str() {
                "GET" => (200, json!({ "data": [unreadable] })),
                _ => staging(seen),
            }
        },
        |seen| match seen.method.as_str() {
            "GET" => (200, json!({ "data": ["nonsense"] })),
            _ => staging(seen),
        },
    ];
    for feed in feeds {
        let channex = FakeChannex::start(feed).await;
        let store = priced(15_000);
        let changed = calendar(linked_property());
        *store.changed.lock().unwrap() = vec![changed.clone()];
        let channels = service(&channex, store.clone());
        assert_eq!(channels.sync().await.unwrap(), 1);
        assert_eq!(offered(&channex), [json!(0), json!(0)]);
        assert_eq!(
            *store.finished.lock().unwrap(),
            [(changed.listing_id, false)],
            "the open nights are sent later"
        );
    }
}

#[tokio::test]
async fn a_feed_that_answers_in_short_pages_is_read_to_the_end() {
    let channex = FakeChannex::start(|seen| {
        let id = if seen.query.contains("page%5D=1") {
            REVISION
        } else {
            OTHER_REVISION
        };
        let data = [revision_json(id, PROPERTY)];
        (200, json!({ "data": data, "meta": { "total": 2 } }))
    })
    .await;
    let feed = channex.client().unacknowledged().await.unwrap();
    assert_eq!(feed.revisions.len(), 2);
    assert!(feed.complete);
}

#[tokio::test]
async fn bookings_are_read_again_between_groups_unless_only_closed_nights_go_out() {
    let healthy: Answer = |seen| match seen.method.as_str() {
        "GET" => (200, json!({ "data": [] })),
        _ => staging(seen),
    };
    let failing: Answer = |seen| match seen.method.as_str() {
        "GET" => (500, json!({})),
        _ => staging(seen),
    };
    for (feed, reads) in [(healthy, 2), (failing, 1)] {
        let channex = FakeChannex::start(feed).await;
        let store = priced(15_000);
        *store.changed.lock().unwrap() = vec![calendar(linked_property()); 6];
        assert_eq!(service(&channex, store).sync().await.unwrap(), 6);
        let read = channex
            .seen()
            .iter()
            .filter(|seen| seen.method == "GET")
            .count();
        assert_eq!(read, reads);
    }
}

#[tokio::test]
async fn an_unreadable_booking_holds_back_only_its_own_place() {
    let channex = FakeChannex::start(|seen| {
        let mut unreadable = revision_json(REVISION, "another-property");
        unreadable["attributes"]["arrival_date"] = json!("soon");
        match seen.method.as_str() {
            "GET" => (200, json!({ "data": [unreadable] })),
            _ => staging(seen),
        }
    })
    .await;
    let store = priced(15_000);
    *store.changed.lock().unwrap() = vec![calendar(linked_property())];
    service(&channex, store.clone()).sync().await.unwrap();
    assert_eq!(offered(&channex), [json!(1), json!(0), json!(0)]);
    assert_eq!(
        *store.holds.lock().unwrap(),
        [("another-property".to_owned(), REVISION.to_owned())]
    );
    assert!(store.finished.lock().unwrap()[0].1);
}

#[tokio::test]
async fn prices_are_sent_even_when_dates_are_refused() {
    let channex = FakeChannex::start(|seen| match seen.path.as_str() {
        "/api/v1/availability" => (429, json!({})),
        "/api/v1/booking_revisions/feed" => (200, json!({ "data": [] })),
        _ => staging(seen),
    })
    .await;
    let store = priced(15_000);
    *store.changed.lock().unwrap() = vec![calendar(linked_property())];
    service(&channex, store.clone()).sync().await.unwrap();
    assert!(
        channex
            .paths()
            .contains(&"POST /api/v1/restrictions".to_owned())
    );
    assert!(!store.finished.lock().unwrap()[0].1);
}

#[tokio::test]
async fn one_booking_that_fails_does_not_hold_up_the_next() {
    let channex = FakeChannex::start(|seen| match seen.path.as_str() {
        "/api/v1/booking_revisions/feed" => (
            200,
            json!({ "data": [
                revision_json(REVISION, PROPERTY),
                revision_json(OTHER_REVISION, PROPERTY),
            ] }),
        ),
        path if path.ends_with("/ack") && path.contains(REVISION) => (500, json!({})),
        _ => staging(seen),
    })
    .await;
    let (channels, store) = linked(&channex).await;
    let intake = channels.sync_feed().await;
    assert_eq!(intake.taken, 2);
    assert_eq!(intake.held, Held::default());
    let acknowledged = format!("POST /api/v1/booking_revisions/{OTHER_REVISION}/ack");
    assert!(channex.paths().contains(&acknowledged));
    assert_eq!(store.revisions.lock().unwrap().len(), 2);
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
    let store = priced(15_000);
    let channels = service(channex, store.clone());
    store
        .link(Uuid::new_v4(), Uuid::new_v4(), &linked_property())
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
    assert_eq!(recorded.amount_cents, Some(42_050));
    assert_eq!(
        recorded.revised_at.unwrap().to_rfc3339(),
        "2027-01-01T11:39:50.111087+00:00"
    );
    assert_eq!(recorded.currency.as_deref(), Some("USD"));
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
    assert_eq!(channels.sync_feed().await.taken, 1);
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

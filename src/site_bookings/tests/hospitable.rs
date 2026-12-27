use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};

use axum::Json;
use axum::extract::{Path, RawQuery, State as Shared};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::time::Instant;

use super::*;

pub(super) const PROPERTY: &str = "c8c9f4d0-adf7-4562-8672-29f047a02b8b";
const TOTAL_CENTS: i64 = 62_900;
const CLEANING_CENTS: i64 = 15_000;
const FEE_CENTS: i64 = 4_790;
const TOKEN: &str = "host-token";
const RENEWED: &str = "renewed-token";

#[derive(Default)]
pub(super) struct World {
    bookings: HashMap<String, Value>,
    queries: Vec<HashMap<String, String>>,
    calls: usize,
    answer: Option<StatusCode>,
    accepts: Option<&'static str>,
}

#[derive(Default)]
pub(super) struct Tokens {
    gone: Mutex<bool>,
    renewals: Mutex<usize>,
}

#[async_trait]
impl HostTokens for Tokens {
    async fn access_token(
        &self,
        _: Uuid,
        _: &ProviderName,
        _: Instant,
    ) -> Result<String, pms::Error> {
        if *self.gone.lock().unwrap() {
            return Err(pms::Error::SignInExpired);
        }
        Ok(TOKEN.to_owned())
    }

    async fn renew(
        &self,
        _: Uuid,
        _: &ProviderName,
        refused: &str,
        _: Instant,
    ) -> Result<String, pms::Error> {
        assert_eq!(refused, TOKEN);
        *self.renewals.lock().unwrap() += 1;
        Ok(RENEWED.to_owned())
    }
}

type Kept = Arc<Mutex<World>>;

pub(super) struct FakeHospitable {
    pub(super) url: String,
    pub(super) tokens: Arc<Tokens>,
    world: Kept,
}

fn refusal(world: &World, headers: &HeaderMap) -> Option<Response> {
    let sent = headers["authorization"].to_str().unwrap();
    if sent != format!("Bearer {}", world.accepts.unwrap_or(TOKEN)) {
        return Some(StatusCode::UNAUTHORIZED.into_response());
    }
    world.answer.map(IntoResponse::into_response)
}

async fn list(
    Shared(world): Shared<Kept>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    let mut world = world.lock().unwrap();
    world.calls += 1;
    if let Some(refusal) = refusal(&world, &headers) {
        return refusal;
    }
    let asked: HashMap<String, String> =
        url::form_urlencoded::parse(query.unwrap_or_default().as_bytes())
            .into_owned()
            .collect();
    let page: usize = asked["page"].parse().unwrap();
    let size: usize = asked["per_page"].parse().unwrap();
    let mut there: Vec<Value> = world
        .bookings
        .values()
        .filter(|booking| {
            let arrival = &booking["arrival_date"].as_str().unwrap()[..10];
            arrival >= asked["start_date"].as_str()
                && arrival <= asked["end_date"].as_str()
                && booking["reservation_status"]["current"]["category"] == asked["status[]"]
        })
        .cloned()
        .collect();
    there.sort_by_key(|booking| booking["id"].to_string());
    let there: Vec<Value> = there
        .into_iter()
        .skip((page - 1) * size)
        .take(size)
        .collect();
    world.queries.push(asked);
    Json(json!({ "data": there })).into_response()
}

async fn one(Shared(world): Shared<Kept>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    let mut world = world.lock().unwrap();
    world.calls += 1;
    if let Some(refusal) = refusal(&world, &headers) {
        return refusal;
    }
    match world.bookings.get(&id) {
        Some(booking) => Json(json!({ "data": booking })).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

impl FakeHospitable {
    pub(super) async fn start() -> Self {
        let world = Kept::default();
        let routes = axum::Router::new()
            .route("/v2/reservations", get(list))
            .route("/v2/reservations/{id}", get(one))
            .with_state(world.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
        Self {
            url,
            tokens: Arc::default(),
            world,
        }
    }

    fn world(&self) -> MutexGuard<'_, World> {
        self.world.lock().unwrap()
    }

    fn change(&self, id: &str, path: &str, value: Value) {
        *self
            .world()
            .bookings
            .get_mut(id)
            .unwrap()
            .pointer_mut(path)
            .unwrap() = value;
    }

    fn calls(&self) -> usize {
        self.world().calls
    }
}

impl Site {
    fn booked_on_hospitable(&self, from: u64, to: u64, guest: Value) -> String {
        let id = Uuid::new_v4().to_string();
        let booking = json!({
            "id": id,
            "platform": "direct",
            "platform_id": format!("HOST-{}", &id[..8]),
            "booking_date": Utc::now().to_rfc3339(),
            "arrival_date": format!("{}T00:00:00-05:00", day(from)),
            "departure_date": format!("{}T00:00:00-05:00", day(to)),
            "reservation_status": { "current": { "category": "accepted", "sub_category": null } },
            "stay_type": "guest_stay",
            "guest": guest,
            "financials": {
                "currency": "USD",
                "guest": {
                    "accommodation": { "label": "Accommodation", "amount": 47_900 },
                    "fees": [{ "label": "Cleaning fee", "amount": CLEANING_CENTS }],
                    "total_price": { "label": "Guest Total Price", "amount": TOTAL_CENTS },
                },
                "host": { "guest_fees": [{ "label": "Cleaning Fee", "amount": -CLEANING_CENTS }] },
            },
        });
        self.hospitable.world().bookings.insert(id.clone(), booking);
        id
    }

    fn our_hospitable_guest(&self) -> Value {
        json!({ "first_name": "M", "last_name": null, "email": format!("{}@EXAMPLE.com", self.guest) })
    }

    async fn stuck_row_looks_now(&self) {
        self.change(
            "UPDATE app.site_bookings SET look_at = now() - interval '1 minute' WHERE listing_id = $1",
        )
        .await;
        self.look_now().await;
    }
}

#[tokio::test]
async fn a_hospitable_booking_is_charged_without_repull() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    site.guest_opens_the_page(14, 17).await;
    let id = site.booked_on_hospitable(14, 17, site.our_hospitable_guest());
    site.stuck_row_looks_now().await;
    site.look_a_day_later().await;

    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
    let booking = site.the_booking().await;
    assert_eq!(booking.status, "booked");
    assert_eq!(booking.total_cents, Some(TOTAL_CENTS));
    assert_eq!(booking.cleaning_cents, Some(CLEANING_CENTS));
    assert_eq!(booking.fee_cents, Some(FEE_CENTS));
    assert_eq!(booking.matched_by.as_deref(), Some("email"));
    let code = format!("HOST-{}", &id[..8]);
    assert_eq!(booking.confirmation_code.as_deref(), Some(code.as_str()));
    let world = site.hospitable.world();
    let asked = &world.queries[0];
    assert_eq!(asked["properties[]"], PROPERTY);
    assert_eq!(asked["include"], "guest,financials");
    assert_eq!(asked["start_date"], day(0).to_string());
    assert_eq!(asked["end_date"], day(28).to_string());
}

#[tokio::test]
async fn hospitable_bookings_from_elsewhere_are_never_charged() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    for (path, value) in [
        ("/platform", json!("airbnb")),
        ("/platform", json!("ical")),
        ("/stay_type", json!("owner_stay")),
        (
            "/booking_date",
            json!((Utc::now() - TimeDelta::hours(1)).to_rfc3339()),
        ),
        (
            "/guest",
            json!({ "first_name": "Maria", "last_name": "Lopez", "email": null }),
        ),
        ("/guest", Value::Null),
        ("/reservation_status/current/category", json!("request")),
        ("/arrival_date", json!("not a date")),
    ] {
        let id = site.booked_on_hospitable(30, 33, site.our_hospitable_guest());
        site.hospitable.change(&id, path, value);
    }
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "opened");
    assert!(site.gateway.state().amounts.is_empty());
}

#[tokio::test]
async fn a_cancelled_hospitable_booking_gives_the_fee_back() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let id = site.booked_on_hospitable(30, 33, site.our_hospitable_guest());
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
    site.hospitable.change(
        &id,
        "/reservation_status/current/category",
        json!("cancelled"),
    );
    site.look_a_day_later().await;
    assert_eq!(site.status().await, "cancelled");
    assert_eq!(site.gateway.state().refunded.len(), 1);
}

#[tokio::test]
async fn a_hospitable_booking_with_only_the_name_waits_for_the_host() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let guest = json!({ "first_name": "maria", "last_name": "STONE", "email": null });
    site.booked_on_hospitable(30, 33, guest);
    site.look_a_day_later().await;
    let asked = site.the_booking().await;
    assert_eq!(asked.status, "asked");
    assert!(site.gateway.state().amounts.is_empty());
    site.store()
        .answer(site.host, asked.id, true)
        .await
        .unwrap();
    site.look_now().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

#[tokio::test]
async fn one_hospitable_booking_counts_once() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    site.guest_opens_the_page(31, 34).await;
    site.booked_on_hospitable(30, 33, site.our_hospitable_guest());
    site.look_a_day_later().await;
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

#[tokio::test]
async fn a_booking_already_counted_through_repull_is_not_counted_again() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    let id = site.booked_on_hospitable(30, 33, site.our_hospitable_guest());
    let store = site.store();
    let mut there = Reservation {
        id: ReservationId::Hospitable(id.clone()),
        on_the_hosts_site: true,
        standing: Standing::Booked,
        check_in: day(30),
        check_out: day(33),
        guest: None,
        total_cents: Some(TOTAL_CENTS),
        cleaning_cents: Some(CLEANING_CENTS),
        fees_listed: false,
        confirmation_code: Some(format!("HOST-{}", &id[..8])),
        pms_reservation_id: None,
        booked_at: Some(Utc::now()),
        first_seen_at: None,
    };
    let unused = async |there: &Reservation| {
        store
            .unused_on_hospitable(site.listing, std::slice::from_ref(there))
            .await
            .unwrap()
    };
    assert_eq!(unused(&there).await, std::slice::from_ref(&id));
    site.change(
        "INSERT INTO app.site_bookings (listing_id, host_id, guest_id, starts_on, ends_on, status, booked_at, reservation_id)
         SELECT id, host_id, host_id, current_date + 30, current_date + 33, 'booked', now(), (random() * 1e15)::bigint + 1
         FROM app.listings WHERE id = $1",
    )
    .await;
    assert_eq!(unused(&there).await, std::slice::from_ref(&id));
    sqlx::query("UPDATE app.site_bookings SET pms_reservation_id = $2 WHERE listing_id = $1")
        .bind(site.listing)
        .bind(&id)
        .execute(&site.admin)
        .await
        .unwrap();
    assert!(unused(&there).await.is_empty());
    there.confirmation_code = None;
    assert!(unused(&there).await.is_empty());
}

#[tokio::test]
async fn a_listing_on_repull_is_not_also_read_from_hospitable() {
    let Some(site) = Site::start().await else {
        return;
    };
    site.link_to_hospitable().await;
    site.guest_opens_the_page(30, 33).await;
    site.booked_on_hospitable(30, 33, site.our_hospitable_guest());
    site.look_a_day_later().await;
    assert_eq!(site.hospitable.calls(), 0);
    assert_eq!(site.status().await, "opened");
}

#[tokio::test]
async fn a_refused_hospitable_token_is_renewed_once() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    site.hospitable.world().accepts = Some(RENEWED);
    site.guest_opens_the_page(30, 33).await;
    site.look_a_day_later().await;
    assert_eq!(*site.hospitable.tokens.renewals.lock().unwrap(), 1);
    assert_eq!(site.hospitable.world().queries.len(), 1);
    assert_eq!(site.status().await, "opened");
}

#[tokio::test]
async fn a_host_who_lost_the_connection_does_not_stop_the_others() {
    for (gone, answer) in [
        (true, None),
        (false, Some(StatusCode::FORBIDDEN)),
        (false, Some(StatusCode::TOO_MANY_REQUESTS)),
        (false, Some(StatusCode::BAD_GATEWAY)),
    ] {
        let (Some(broken), Some(fine)) = (Site::on_hospitable().await, Site::on_hospitable().await)
        else {
            return;
        };
        *broken.hospitable.tokens.gone.lock().unwrap() = gone;
        broken.hospitable.world().answer = answer;
        broken.guest_opens_the_page(30, 33).await;
        broken.look_a_day_later().await;
        let waits: bool = sqlx::query_scalar(
            "SELECT look_at IS NULL FROM app.site_bookings WHERE listing_id = $1",
        )
        .bind(broken.listing)
        .fetch_one(&broken.admin)
        .await
        .unwrap();
        let lasting = gone || answer == Some(StatusCode::FORBIDDEN);
        assert_eq!(waits, lasting, "{gone} {answer:?}");
        assert_eq!(broken.status().await, "opened");

        fine.guest_opens_the_page(30, 33).await;
        fine.booked_on_hospitable(30, 33, fine.our_hospitable_guest());
        fine.look_a_day_later().await;
        assert_eq!(fine.gateway.state().amounts, [FEE_CENTS]);
    }
}

#[tokio::test]
async fn hospitable_money_is_read_with_care() {
    let guest_fees = "/financials/guest/fees";
    let host_fees = "/financials/host/guest_fees";
    for (changes, expected) in [
        (vec![(guest_fees, json!([]))], Some(FEE_CENTS)),
        (vec![(guest_fees, json!([])), (host_fees, json!([]))], None),
        (
            vec![
                (guest_fees, json!([{ "label": "Pet fee", "amount": 2_000 }])),
                (host_fees, json!([])),
            ],
            Some(6_290),
        ),
        (vec![("/financials/currency", json!("EUR"))], None),
        (vec![("/financials/guest/total_price", Value::Null)], None),
        (vec![("/financials", Value::Null)], None),
    ] {
        let Some(site) = Site::on_hospitable().await else {
            return;
        };
        site.guest_opens_the_page(30, 33).await;
        let id = site.booked_on_hospitable(30, 33, site.our_hospitable_guest());
        for (path, value) in changes.clone() {
            site.hospitable.change(&id, path, value);
        }
        site.look_a_day_later().await;
        assert_eq!(site.status().await, "booked", "{changes:?}");
        let charged: Vec<i64> = expected.into_iter().collect();
        assert_eq!(site.gateway.state().amounts, charged, "{changes:?}");
    }
}

#[tokio::test]
async fn every_page_of_hospitable_bookings_is_read() {
    let Some(site) = Site::on_hospitable().await else {
        return;
    };
    site.guest_opens_the_page(30, 33).await;
    let stranger = json!({ "first_name": "A", "last_name": "B", "email": "a@example.com" });
    for _ in 0..100 {
        site.booked_on_hospitable(30, 33, stranger.clone());
    }
    let id = site.booked_on_hospitable(30, 33, site.our_hospitable_guest());
    let last = "ffffffff-ffff-4fff-8fff-ffffffffffff".to_owned();
    let mut booking = site.hospitable.world().bookings.remove(&id).unwrap();
    let last = format!("{}{}", &last[..24], &id[24..]);
    booking["id"] = json!(last);
    site.hospitable.world().bookings.insert(last, booking);
    site.look_a_day_later().await;
    assert_eq!(site.gateway.state().amounts, [FEE_CENTS]);
}

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use chrono::{Days, NaiveDate, Utc};
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

use super::changes::{WRONG_CURRENCY, WRONG_PRICE, WRONG_ROOM, WRONG_SHAPE};
use super::*;
use crate::bookings::{self, BookingService, CreateBookingInput, PostgresBookingStore};
use crate::calendars::{CalendarService, PostgresCalendarStore, WebFetcher};
use crate::listings::{
    Address, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::pricing::{self, PostgresPricingStore, PricingService};
use crate::{db, public_web, testing};

const KEY: &str = "a-channex-test-key-of-enough-length";

fn day(offset: u64) -> NaiveDate {
    NaiveDate::from_ymd_opt(2027, 3, 1).unwrap() + Days::new(offset)
}

fn rates(rate: Value, currency: &str) -> Value {
    json!([{ "rate": rate, "currency": currency, "fraction_size": 2, "occupancy": 4 }])
}

fn restriction(from: NaiveDate, to: NaiveDate, fields: Value) -> Value {
    let mut attributes = json!({
        "room_type_id": ROOM_TYPE_ID, "rate_plan_id": RATE_PLAN_ID,
        "date_from": from, "date_to": to,
    });
    for (name, value) in fields.as_object().unwrap() {
        attributes[name] = value.clone();
    }
    json!({ "type": "restriction_changes", "attributes": attributes })
}

fn rooms(from: NaiveDate, to: NaiveDate, availability: i64) -> Value {
    json!({ "type": "availability_changes", "attributes": {
        "room_type_id": ROOM_TYPE_ID, "rate_plan_id": RATE_PLAN_ID,
        "date_from": from, "date_to": to, "availability": availability,
    } })
}

#[test]
fn keys_must_be_long_and_codes_are_random() {
    assert_eq!(key_from("  "), Ok(None));
    assert!(key_from("short").is_err());
    assert_eq!(key_from(KEY), Ok(Some(KEY.to_owned())));
    let code = new_code();
    assert_eq!(code.len(), "BG-".len() + 29);
    assert_ne!(code, new_code());
}

#[test]
fn a_range_covers_both_of_its_dates_and_later_changes_win() {
    let read = read_changes(
        &[
            restriction(
                day(0),
                day(2),
                json!({ "rates": rates(json!("200.00"), "USD"), "min_stay_arrival": 3 }),
            ),
            rooms(day(1), day(1), 0),
            restriction(
                day(2),
                day(2),
                json!({ "rates": rates(json!("250.5"), "usd") }),
            ),
        ],
        4,
        day(0),
    );
    assert_eq!(read.problem, None);
    assert_eq!(read.nights.len(), 3);
    assert_eq!(read.nights[&day(0)].price_cents, Some(20_000));
    assert_eq!(read.nights[&day(1)].sold_out, Some(true));
    assert_eq!(read.nights[&day(1)].price_cents, Some(20_000));
    assert_eq!(read.nights[&day(2)].price_cents, Some(25_050));
    assert_eq!(read.nights[&day(2)].minimum_nights, Some(3));
}

#[test]
fn past_and_far_dates_are_left_out() {
    let read = read_changes(&[rooms(day(0) - Days::new(400), day(5000), 1)], 4, day(10));
    assert_eq!(read.nights.keys().next(), Some(&day(9)));
    assert_eq!(read.nights.keys().next_back(), Some(&day(741)));
}

#[test]
fn a_bad_price_is_reported_without_losing_the_closed_dates() {
    for (rate, currency, problem) in [
        (json!("200.00"), "GBP", WRONG_CURRENCY),
        (json!("0.00"), "USD", WRONG_PRICE),
        (json!("200.005"), "USD", WRONG_PRICE),
        (json!("-5"), "USD", WRONG_PRICE),
        (json!("1e3"), "USD", WRONG_PRICE),
        (json!("100000.01"), "USD", WRONG_PRICE),
    ] {
        let fields = json!({ "rates": rates(rate.clone(), currency), "stop_sell": true });
        let read = read_changes(&[restriction(day(0), day(0), fields)], 4, day(0));
        assert_eq!(read.problem, Some(problem), "{rate} {currency}");
        assert_eq!(read.nights[&day(0)].stop_sell, Some(true));
        assert_eq!(read.nights[&day(0)].price_cents, None);
    }
}

#[test]
fn changes_for_another_room_or_in_another_shape_are_refused() {
    let mut other_room = rooms(day(0), day(0), 1);
    other_room["attributes"]["room_type_id"] = json!("another");
    let read = read_changes(&[other_room], 4, day(0));
    assert_eq!((read.problem, read.nights.len()), (Some(WRONG_ROOM), 0));
    let unreadable =
        json!({ "type": "availability_changes", "attributes": { "date_from": "soon" } });
    let read = read_changes(&[unreadable], 4, day(0));
    assert_eq!((read.problem, read.nights.len()), (Some(WRONG_SHAPE), 0));
}

#[test]
fn a_change_that_cannot_be_applied_is_never_reported_as_accepted() {
    let backwards = rooms(day(3), day(1), 0);
    let mut no_value = rooms(day(0), day(0), 0);
    no_value["attributes"]
        .as_object_mut()
        .unwrap()
        .remove("availability");
    for change in [backwards, no_value] {
        let read = read_changes(std::slice::from_ref(&change), 4, day(0));
        assert_eq!(read.problem, Some(WRONG_SHAPE), "{change}");
        assert!(read.nights.is_empty(), "{change}");
    }
}

#[test]
fn an_unreadable_price_does_not_lose_the_closed_dates_sent_with_it() {
    for prices in [
        json!("210.00"),
        json!([{ "currency": "USD" }]),
        json!([{ "rate": "210.00", "currency": "USD", "occupancy": "four" }]),
    ] {
        let fields = json!({ "rates": prices, "stop_sell": true });
        let read = read_changes(&[restriction(day(0), day(0), fields)], 4, day(0));
        assert_eq!(read.problem, Some(WRONG_PRICE), "{prices}");
        assert_eq!(read.nights[&day(0)].stop_sell, Some(true), "{prices}");
        assert_eq!(read.nights[&day(0)].price_cents, None, "{prices}");
    }
}

struct Home {
    pool: PgPool,
    host: Uuid,
    listing: Uuid,
    service: Arc<Service>,
    channex: Router,
}

impl Home {
    async fn open() -> Option<Self> {
        let pool = testing::pool().await?;
        let host = testing::signed_up_account(&pool).await;
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Channex Sync House".to_owned(),
                    description: "A complete listing used by the Channex test.".to_owned(),
                    address: Address {
                        line1: format!("6 Test Way {}", testing::unique_street_code()),
                        city: "Phoenix".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 33.4,
                        longitude: -112.1,
                        ..Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::HOUSE,
                    max_guests: 4,
                    minimum_age_to_book: 21,
                    bedrooms: 2,
                    beds: 2,
                    bathrooms: 1.5,
                    ..CreateListingInput::default()
                },
            )
            .await
            .expect("create listing")
            .id;
        let mut tx = db::user_tx(&pool, host).await.unwrap();
        sqlx::query(
            "UPDATE app.listings SET status = 'published', nightly_price_cents = 10000 WHERE id = $1",
        )
        .bind(listing)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let store = Arc::new(PostgresStore::new(pool.clone()));
        let service = Arc::new(Service::new(store, KEY.to_owned()));
        let channex = Router::new()
            .route("/test_connection/", get(test_connection))
            .route("/mapping_details/", get(mapping_details))
            .route("/changes/", post(changes))
            .with_state(service.clone());
        Some(Self {
            pool,
            host,
            listing,
            service,
            channex,
        })
    }

    async fn call(&self, key: &str, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("api-key", key)
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.channex.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn push(&self, code: &str, changes: &[Value]) -> (StatusCode, Value) {
        let body = json!({ "data": [{ "type": "changes_notification", "attributes": {
            "request_id": Uuid::new_v4(), "hotel_code": code, "changes": changes,
        } }] });
        self.call(KEY, "POST", "/changes/", body).await
    }

    async fn book(&self, from: NaiveDate, to: NaiveDate) -> Result<(), bookings::Error> {
        let guest = testing::signed_up_account(&self.pool).await;
        BookingService::new(Arc::new(PostgresBookingStore::new(self.pool.clone())))
            .create_booking(
                guest,
                CreateBookingInput {
                    listing_id: self.listing,
                    starts_on: from,
                    ends_on: to,
                    expected_total_cents: None,
                },
            )
            .await
            .map(|_| ())
    }

    async fn refuses(&self, from: NaiveDate, to: NaiveDate) -> bool {
        matches!(
            self.book(from, to).await,
            Err(bookings::Error::BookingOverlaps)
        )
    }
}

#[tokio::test]
async fn a_code_connects_one_listing_and_stops_working_when_replaced() {
    let Some(home) = Home::open().await else {
        return;
    };
    let stranger = testing::signed_up_account(&home.pool).await;
    assert!(matches!(
        home.service.connect(stranger, home.listing).await,
        Err(Error::ListingNotFound)
    ));
    let first = home.service.connect(home.host, home.listing).await.unwrap();
    assert_eq!(first.status, Status::Waiting);
    assert!(
        home.service
            .store
            .connections(stranger)
            .await
            .unwrap()
            .is_empty()
    );

    let path = |name: &str, code: &str| format!("/{name}/?hotel_code={code}");
    let test = path("test_connection", &first.code);
    let wrong_key = home.call("wrong", "GET", &test, Value::Null).await;
    assert_eq!(wrong_key.0, StatusCode::FORBIDDEN);
    let listing_id = path("test_connection", &home.listing.to_string());
    let public_id = home.call(KEY, "GET", &listing_id, Value::Null).await;
    assert_eq!(public_id.0, StatusCode::NOT_FOUND);
    let tested = home.call(KEY, "GET", &test, Value::Null).await;
    assert_eq!(tested, (StatusCode::OK, json!({ "success": true })));

    let details = path("mapping_details", &first.code);
    let (_, mapping) = home.call(KEY, "GET", &details, Value::Null).await;
    let room = &mapping["data"]["attributes"]["room_types"][0];
    assert_eq!(room["title"], "Channex Sync House");
    assert_eq!(room["rate_plans"][0]["max_persons"], 4);
    assert_eq!(room["rate_plans"][0]["currency"], "USD");

    let second = home.service.connect(home.host, home.listing).await.unwrap();
    assert_ne!(second.code, first.code);
    let replaced = home.push(&first.code, &[rooms(day(0), day(0), 0)]).await;
    assert_eq!(replaced.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn synced_dates_prices_and_rules_reach_bookings() {
    let Some(home) = Home::open().await else {
        return;
    };
    let code = home
        .service
        .connect(home.host, home.listing)
        .await
        .unwrap()
        .code;
    let first = Utc::now().date_naive() + Days::new(40);
    let date = |offset: u64| first + Days::new(offset);
    let open = [
        rooms(date(0), date(30), 1),
        rooms(date(5), date(6), 0),
        restriction(
            date(0),
            date(30),
            json!({ "rates": rates(json!("210.00"), "USD"), "stop_sell": false }),
        ),
        restriction(date(10), date(10), json!({ "closed_to_arrival": true })),
        restriction(date(13), date(13), json!({ "closed_to_departure": true })),
        restriction(date(20), date(20), json!({ "max_stay": 2 })),
    ];
    let (status, answer) = home.push(&code, &open).await;
    assert_eq!(status, StatusCode::OK, "{answer}");

    assert!(home.refuses(date(4), date(6)).await, "a sold out night");
    for (from, to) in [(10, 12), (11, 13), (20, 23)] {
        let refused = home.book(date(from), date(to)).await;
        assert!(matches!(refused, Err(bookings::Error::OutsideStayRules)));
    }
    assert!(home.refuses(date(60), date(62)).await, "never sent as open");
    home.book(date(2), date(5)).await.expect("open nights");

    // Reopening one reason must not reopen the other.
    home.push(
        &code,
        &[restriction(date(5), date(6), json!({ "stop_sell": false }))],
    )
    .await;
    assert!(home.refuses(date(5), date(7)).await, "still sold out");

    let pricing = PricingService::new(Arc::new(PostgresPricingStore::new(home.pool.clone())));
    let stay = pricing::Dates {
        from: date(8),
        to: date(10),
    };
    let quote = pricing.quote(home.listing, stay).await.unwrap();
    assert_eq!(quote.stay_cents, 42_000);
    let change = pricing::Change {
        dates: stay,
        price_cents: Some(5_000),
        minimum_nights: None,
    };
    assert!(matches!(
        pricing.set_rates(home.host, home.listing, change).await,
        Err(pricing::Error::Synced)
    ));

    let pounds = json!({ "rates": rates(json!("99.00"), "GBP"), "stop_sell": true });
    let (status, _) = home
        .push(&code, &[restriction(date(8), date(8), pounds)])
        .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(home.refuses(date(8), date(9)).await, "closed all the same");
    let shown = home
        .service
        .connection(home.host, home.listing)
        .await
        .unwrap();
    assert_eq!(shown.status, Status::Connected);
    assert_eq!(shown.problem, WRONG_CURRENCY);
}

#[tokio::test]
async fn the_calendar_sweep_leaves_channex_alone_and_disconnecting_keeps_dates_closed() {
    let Some(home) = Home::open().await else {
        return;
    };
    let code = home
        .service
        .connect(home.host, home.listing)
        .await
        .unwrap()
        .code;
    let first = Utc::now().date_naive() + Days::new(40);
    let date = |offset: u64| first + Days::new(offset);
    let pricing = PricingService::new(Arc::new(PostgresPricingStore::new(home.pool.clone())));
    let own_price = |night: u64| pricing::Change {
        dates: pricing::Dates {
            from: date(night),
            to: date(night + 1),
        },
        price_cents: Some(5_000),
        minimum_nights: None,
    };
    let set = pricing
        .set_rates(home.host, home.listing, own_price(5))
        .await;
    set.expect("before syncing");
    let synced_price = json!({ "rates": rates(json!("210.00"), "USD") });
    home.push(
        &code,
        &[
            rooms(date(0), date(9), 1),
            rooms(date(3), date(3), 0),
            restriction(date(6), date(7), synced_price),
        ],
    )
    .await;

    let fetcher = WebFetcher::new(
        public_web::Client::new(crate::calendars::CALENDAR_FETCH_DEADLINE).unwrap(),
    );
    let calendars = CalendarService::new(
        Arc::new(PostgresCalendarStore::new(home.pool.clone())),
        Arc::new(fetcher),
    );
    let overview = calendars.overview(home.host, home.listing).await.unwrap();
    assert!(overview.feeds.is_empty());
    assert!(overview.blocks.iter().all(|b| b.feed_name == "Channex"));
    calendars
        .sync_listing(home.host, home.listing)
        .await
        .unwrap();

    assert!(matches!(
        home.service.store.release(home.host, home.listing).await,
        Err(Error::StillConnected)
    ));
    home.service
        .store
        .disconnect(home.host, home.listing)
        .await
        .unwrap();
    assert_eq!(
        home.push(&code, &[rooms(date(3), date(3), 1)]).await.0,
        StatusCode::NOT_FOUND
    );
    assert!(home.refuses(date(3), date(4)).await, "still closed");
    let set = pricing
        .set_rates(home.host, home.listing, own_price(6))
        .await;
    set.expect("after disconnecting");

    home.service
        .store
        .release(home.host, home.listing)
        .await
        .unwrap();
    home.book(date(3), date(4)).await.expect("opened again");
    let nights = pricing::Dates {
        from: date(5),
        to: date(8),
    };
    let quote = pricing.quote(home.listing, nights).await.unwrap();
    assert_eq!(
        quote.stay_cents,
        5_000 + 5_000 + 10_000,
        "only the synced price is cleared"
    );
    assert!(matches!(
        home.service.connection(home.host, home.listing).await,
        Err(Error::NotConnected)
    ));
}

use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::get;
use chrono::{Days, Months, NaiveDate, TimeZone, Utc};
use tower::ServiceExt;

use super::http::parse_dates;
use super::*;
use crate::testing;
use crate::web::CurrentUser;

#[test]
fn discounts_round_and_stay_within_bounds() {
    for (name, stay, percent, want) in [
        ("ten percent of a round stay", 30000, 10, 3000),
        ("half a cent rounds up", 1010, 5, 51),
        ("under half a cent rounds down", 1009, 5, 50),
        ("zero percent", 30000, 0, 0),
        ("negative percent", 30000, -5, 0),
        ("percent above the maximum is capped", 10000, 150, 10000),
        ("zero stay", 0, 10, 0),
        ("negative stay", -100, 10, 0),
        ("one cent stay never goes below zero", 1, 20, 0),
        ("very large stay", 1_000_000_000, 15, 150_000_000),
    ] {
        assert_eq!(discount_cents(stay, percent), want, "{name}");
    }
}

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 6, day).unwrap()
}

fn base_quote() -> Quote {
    Quote {
        nights: vec![
            Night {
                date: "2026-06-01".into(),
                price_cents: 10000,
            },
            Night {
                date: "2026-06-02".into(),
                price_cents: 20000,
            },
        ],
        stay_cents: 30000,
        total_cents: 30000,
        minimum_nights: 1,
        currency: "usd".into(),
        ..Quote::default()
    }
}

#[derive(Default)]
struct StoreStub {
    saved: Mutex<bool>,
}

#[async_trait]
impl Store for StoreStub {
    async fn quote(&self, _: Uuid, _: Dates) -> Result<Quote, Error> {
        Ok(base_quote())
    }

    async fn time_zone(&self, _: Uuid, _: Uuid) -> Result<String, Error> {
        Ok("America/Los_Angeles".into())
    }

    async fn rates(&self, _: Uuid, _: Uuid, _: Dates) -> Result<Rates, Error> {
        Ok(Rates::default())
    }

    async fn set_rates(&self, _: Uuid, _: Uuid, _: Change) -> Result<(), Error> {
        *self.saved.lock().unwrap() = true;
        Ok(())
    }
}

struct DiscountsStub(Option<(&'static str, i64)>);

#[async_trait]
impl GuestDiscounts for DiscountsStub {
    async fn guest_discount(&self, _: Uuid, _: Uuid) -> Result<(String, i64), Error> {
        match self.0 {
            Some((tier, percent)) => Ok((tier.into(), percent)),
            None => Err(Error::Discount(anyhow::anyhow!("down"))),
        }
    }
}

fn service(discounts: DiscountsStub) -> PricingService {
    PricingService::new(Arc::new(StoreStub::default())).with_discounts(Arc::new(discounts))
}

fn stay_dates() -> Dates {
    Dates {
        from: date(1),
        to: date(3),
    }
}

async fn guest_quote(service: &PricingService) -> Result<Quote, Error> {
    service
        .quote_for_guest(Uuid::new_v4(), Uuid::new_v4(), stay_dates())
        .await
}

#[tokio::test]
async fn an_anonymous_quote_has_no_discount() {
    let quote = service(DiscountsStub(Some(("top", 15))))
        .quote(Uuid::new_v4(), stay_dates())
        .await
        .unwrap();
    assert_eq!(
        quote,
        Quote {
            stay_before_discount_cents: 30000,
            ..base_quote()
        }
    );
}

#[tokio::test]
async fn a_guest_quote_discounts_the_stay() {
    let quote = guest_quote(&service(DiscountsStub(Some(("great", 10)))))
        .await
        .unwrap();
    assert_eq!(
        quote,
        Quote {
            guest_tier: "great".into(),
            discount_percent: 10,
            discount_cents: 3000,
            stay_before_discount_cents: 30000,
            stay_cents: 27000,
            total_cents: 27000,
            ..base_quote()
        }
    );
}

#[tokio::test]
async fn a_new_guest_sees_the_tier_with_no_discount() {
    let quote = guest_quote(&service(DiscountsStub(Some(("new", 0)))))
        .await
        .unwrap();
    assert_eq!(quote.guest_tier, "new");
    assert_eq!((quote.discount_cents, quote.total_cents), (0, 30000));
}

#[tokio::test]
async fn without_discounts_configured_a_guest_quote_is_undiscounted() {
    let service = PricingService::new(Arc::new(StoreStub::default()));
    let quote = guest_quote(&service).await.unwrap();
    assert_eq!((quote.discount_cents, quote.total_cents), (0, 30000));
}

struct CheckoutStub(Option<Uuid>);

#[async_trait]
impl DirectCheckout for CheckoutStub {
    async fn offers_direct_checkout(&self, listing_id: Uuid) -> anyhow::Result<bool> {
        match self.0 {
            Some(linked) => Ok(linked == listing_id),
            None => Err(anyhow::anyhow!("links are down")),
        }
    }
}

#[tokio::test]
async fn only_a_place_with_direct_checkout_says_so_and_others_leave_the_field_out() {
    let linked = Uuid::new_v4();
    let service = service(DiscountsStub(Some(("new", 0))))
        .with_direct_checkout(Arc::new(CheckoutStub(Some(linked))));

    let offered = service.quote(linked, stay_dates()).await.unwrap();
    let for_guest = service
        .quote_for_guest(Uuid::new_v4(), linked, stay_dates())
        .await
        .unwrap();
    let other = service.quote(Uuid::new_v4(), stay_dates()).await.unwrap();

    assert!(offered.direct_checkout && for_guest.direct_checkout);
    assert!(!other.direct_checkout);
    let shown = serde_json::to_value(&offered).unwrap();
    assert_eq!(shown["direct_checkout"], serde_json::json!(true));
    let hidden = serde_json::to_value(&other).unwrap();
    assert_eq!(hidden.get("direct_checkout"), None);
}

struct PaymentsOn;

#[async_trait]
impl GuestPayments for PaymentsOn {
    async fn takes_payment(&self, _: Uuid) -> anyhow::Result<bool> {
        Ok(true)
    }
}

#[tokio::test]
async fn a_place_with_the_hosts_checkout_never_takes_payment_here() {
    let linked = Uuid::new_v4();
    let service = service(DiscountsStub(Some(("new", 0))))
        .with_direct_checkout(Arc::new(CheckoutStub(Some(linked))))
        .with_guest_payments(Arc::new(PaymentsOn));

    let on_host_page = service.quote(linked, stay_dates()).await.unwrap();
    let other = service.quote(Uuid::new_v4(), stay_dates()).await.unwrap();

    assert!(on_host_page.direct_checkout && !on_host_page.pays_here);
    assert!(!other.direct_checkout && other.pays_here);
}

struct LinkedStore;

#[async_trait]
impl Store for LinkedStore {
    async fn quote(&self, listing_id: Uuid, stay: Dates) -> Result<Quote, Error> {
        let quote = StoreStub::default().quote(listing_id, stay).await?;
        Ok(Quote {
            booking_link: true,
            ..quote
        })
    }

    async fn time_zone(&self, _: Uuid, _: Uuid) -> Result<String, Error> {
        Err(Error::ListingNotFound)
    }

    async fn rates(&self, _: Uuid, _: Uuid, _: Dates) -> Result<Rates, Error> {
        Err(Error::ListingNotFound)
    }

    async fn set_rates(&self, _: Uuid, _: Uuid, _: Change) -> Result<(), Error> {
        Err(Error::ListingNotFound)
    }
}

#[tokio::test]
async fn a_place_with_a_booking_link_promises_no_discount_and_takes_no_payment_here() {
    let listing = Uuid::new_v4();
    let service = PricingService::new(Arc::new(LinkedStore))
        .with_discounts(Arc::new(DiscountsStub(Some(("great", 10)))))
        .with_direct_checkout(Arc::new(CheckoutStub(Some(listing))))
        .with_guest_payments(Arc::new(PaymentsOn));

    let quote = service
        .quote_for_guest(Uuid::new_v4(), listing, stay_dates())
        .await
        .unwrap();

    assert!(quote.booking_link && !quote.direct_checkout && !quote.pays_here);
    assert_eq!((quote.discount_cents, quote.total_cents), (0, 30000));
}

#[tokio::test]
async fn a_failed_direct_checkout_check_still_prices_the_stay_without_the_field() {
    let service =
        service(DiscountsStub(Some(("new", 0)))).with_direct_checkout(Arc::new(CheckoutStub(None)));
    let unconfigured = PricingService::new(Arc::new(StoreStub::default()));

    let quote = service.quote(Uuid::new_v4(), stay_dates()).await.unwrap();
    let plain = unconfigured
        .quote(Uuid::new_v4(), stay_dates())
        .await
        .unwrap();

    assert!(!quote.direct_checkout && !plain.direct_checkout);
    assert_eq!(quote.total_cents, 30000);
}

#[tokio::test]
async fn a_guest_quote_fails_when_the_discount_cannot_be_worked_out() {
    assert!(guest_quote(&service(DiscountsStub(None))).await.is_err());
}

#[tokio::test]
async fn only_sensible_changes_from_today_are_saved() {
    let two_years = |day| date(day).checked_add_months(Months::new(24)).unwrap();
    let range = |from, to| Dates { from, to };
    let change = |dates, price_cents, minimum_nights| Change {
        dates,
        price_cents,
        minimum_nights,
    };
    let yesterday = NaiveDate::from_ymd_opt(2026, 5, 31).unwrap();
    for (name, change, want) in [
        (
            "today where the place is",
            change(range(date(1), date(2)), Some(100), None),
            None,
        ),
        (
            "yesterday",
            change(range(yesterday, date(2)), Some(100), None),
            Some("you cannot change prices for past dates"),
        ),
        (
            "ends before it starts",
            change(range(date(5), date(5)), Some(100), None),
            Some("choose a start date and a later end date"),
        ),
        (
            "more than a year at once",
            change(
                range(date(2), date(2).checked_add_days(Days::new(367)).unwrap()),
                None,
                None,
            ),
            Some("change up to one year of dates at a time, within the next two years"),
        ),
        (
            "further than two years",
            change(range(two_years(2), two_years(3)), None, None),
            Some("change up to one year of dates at a time, within the next two years"),
        ),
        (
            "under a dollar",
            change(range(date(2), date(3)), Some(99), None),
            Some("enter a price from $1 to $100,000"),
        ),
        (
            "a minimum of zero nights",
            change(range(date(2), date(3)), None, Some(0)),
            Some("the minimum stay must be from 1 to 90 nights"),
        ),
    ] {
        let store = Arc::new(StoreStub::default());
        let now = Utc.with_ymd_and_hms(2026, 6, 2, 3, 0, 0).unwrap();
        let service = PricingService::with_clock(store.clone(), Arc::new(move || now));
        let result = service
            .set_rates(Uuid::new_v4(), Uuid::new_v4(), change)
            .await;
        assert_eq!(
            result.err().map(|error| error.to_string()).as_deref(),
            want,
            "{name}"
        );
        assert_eq!(*store.saved.lock().unwrap(), want.is_none(), "{name}");
    }
}

#[test]
fn a_stay_across_a_daylight_saving_change_counts_every_night() {
    assert_eq!(parse_dates("2026-03-07", "2026-03-10").unwrap().nights(), 3);
    for loose in ["2026-3-07", "+026-03-07", "2026-02-30", " 2026-03-07"] {
        assert!(parse_dates(loose, "2026-03-10").is_err(), "{loose}");
    }
}

#[derive(Default)]
struct ManagerStub {
    anonymous: Mutex<u32>,
    guest: Mutex<Option<Uuid>>,
}

#[async_trait]
impl Manager for ManagerStub {
    async fn quote(&self, _: Uuid, _: Dates) -> Result<Quote, Error> {
        *self.anonymous.lock().unwrap() += 1;
        Ok(Quote::default())
    }

    async fn quote_for_guest(&self, guest_id: Uuid, _: Uuid, _: Dates) -> Result<Quote, Error> {
        *self.guest.lock().unwrap() = Some(guest_id);
        Ok(Quote {
            guest_tier: "good".into(),
            discount_percent: 5,
            ..Quote::default()
        })
    }

    async fn rates(&self, _: Uuid, _: Uuid, _: Dates) -> Result<Rates, Error> {
        Err(Error::NotListingOwner)
    }

    async fn set_rates(&self, _: Uuid, _: Uuid, _: Change) -> Result<Rates, Error> {
        Ok(Rates::default())
    }
}

async fn send(
    stub: Arc<ManagerStub>,
    method: &str,
    path: &str,
    body: &str,
    user: Option<Uuid>,
) -> (u16, serde_json::Value) {
    let manager: Arc<dyn Manager> = stub;
    let app = Router::new()
        .route("/listings/{listing_id}/quote", get(quote))
        .route(
            "/listings/{listing_id}/night-rates",
            get(rates).put(set_rates),
        )
        .with_state(manager);
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if let Some(user) = user {
        request.extensions_mut().insert(CurrentUser(user));
    }
    let response = app.oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    assert!(response.headers().get("cache-control").is_none());
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn quote_path() -> String {
    format!(
        "/listings/{}/quote?starts_on=2026-06-01&ends_on=2026-06-03",
        Uuid::new_v4()
    )
}

#[tokio::test]
async fn the_quote_route_uses_the_signed_in_guest_when_there_is_one() {
    let guest = Uuid::new_v4();
    let stub = Arc::new(ManagerStub::default());
    let (_, body) = send(stub.clone(), "GET", &quote_path(), "", Some(guest)).await;
    assert_eq!(*stub.guest.lock().unwrap(), Some(guest));
    assert_eq!(*stub.anonymous.lock().unwrap(), 0);
    assert_eq!(body["guest_tier"], "good");
    assert_eq!(body["discount_percent"], 5);
}

#[tokio::test]
async fn the_quote_route_without_sign_in_is_anonymous() {
    let stub = Arc::new(ManagerStub::default());
    let (_, body) = send(stub.clone(), "GET", &quote_path(), "", None).await;
    for field in [
        "stay_before_discount_cents",
        "guest_tier",
        "discount_percent",
        "discount_cents",
        "stay_cents",
        "total_cents",
    ] {
        assert!(body.get(field).is_some(), "missing {field}");
    }
    assert_eq!(*stub.anonymous.lock().unwrap(), 1);
    assert_eq!(*stub.guest.lock().unwrap(), None);
    assert_eq!(body["guest_tier"], "");
    assert_eq!(body["discount_percent"], 0);
}

#[tokio::test]
async fn rate_routes_map_their_failures() {
    let listing = Uuid::new_v4();
    let path = format!("/listings/{listing}/night-rates?from=2026-06-01&to=2026-06-03");
    let user = Some(Uuid::new_v4());
    let stub = Arc::new(ManagerStub::default());
    for (method, path, body, user, status, message) in [
        (
            "GET",
            path.as_str(),
            "",
            None,
            401,
            "authentication required",
        ),
        (
            "GET",
            path.as_str(),
            "",
            user,
            403,
            "only the host can change these prices",
        ),
        (
            "GET",
            "/listings/nope/night-rates",
            "",
            user,
            404,
            "listing not found",
        ),
        (
            "PUT",
            path.as_str(),
            "{} {}",
            user,
            400,
            "invalid JSON request",
        ),
        (
            "PUT",
            path.as_str(),
            "{}",
            user,
            400,
            "choose a start date and a later end date",
        ),
    ] {
        let (got, response) = send(stub.clone(), method, path, body, user).await;
        assert_eq!((got, response["error"].as_str()), (status, Some(message)));
    }
}

#[tokio::test]
async fn prices_by_date_round_trip_through_the_database() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let stranger = testing::signed_up_account(&pool).await;
    let listing = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.listings (id, host_id, title, description, address_line1, city, country_code, latitude, longitude,
             listing_type, property_type, max_guests, minimum_age_to_book, bedrooms, beds, bathrooms, status, created_at, updated_at,
             nightly_price_cents)
         VALUES ($1, $2, 'Quiet cabin', 'A quiet cabin near the lake.', $3, 'Denver', 'US', 39.7, -104.9,
             'entire_place', 'cabin', 2, 18, 1, 1, 1, 'published', now(), now(), 10000)",
    )
    .bind(listing)
    .bind(host)
    .bind(format!("1 {} St", testing::unique_street_code()))
    .execute(&admin)
    .await
    .unwrap();
    let service = PricingService::new(Arc::new(PostgresPricingStore::new(pool)));
    let first = Utc::now()
        .date_naive()
        .checked_add_days(Days::new(30))
        .unwrap();
    let night = |offset| first.checked_add_days(Days::new(offset)).unwrap();
    let second = Dates {
        from: night(1),
        to: night(2),
    };
    let change = Change {
        dates: second,
        price_cents: Some(25000),
        minimum_nights: None,
    };
    assert!(matches!(
        service.set_rates(stranger, listing, change).await,
        Err(Error::NotListingOwner)
    ));
    assert!(matches!(
        service.set_rates(host, Uuid::new_v4(), change).await,
        Err(Error::ListingNotFound)
    ));
    let saved = service.set_rates(host, listing, change).await.unwrap();
    assert_eq!(saved.base_price_cents, 10000);
    assert_eq!(saved.rates.len(), 1);
    assert_eq!(saved.rates[0].price_cents, Some(25000));
    assert_eq!(saved.rates[0].minimum_nights, None);

    let stay = Dates {
        from: first,
        to: night(3),
    };
    let quote = service.quote(listing, stay).await.unwrap();
    assert_eq!(quote.stay_cents, 45000);
    assert_eq!(quote.nights.len(), 3);
    assert_eq!(quote.currency, "USD");
    assert_eq!(quote.minimum_nights, 1);

    let cleared = Change {
        price_cents: None,
        ..change
    };
    assert!(
        service
            .set_rates(host, listing, cleared)
            .await
            .unwrap()
            .rates
            .is_empty()
    );
    assert!(matches!(
        service.quote(Uuid::new_v4(), stay).await,
        Err(Error::ListingNotFound)
    ));
}

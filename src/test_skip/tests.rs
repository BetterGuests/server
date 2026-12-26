use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::Response;
use axum::routing::get;
use chrono::{Days, TimeZone};
use chrono_tz::America::Los_Angeles;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt;

use super::service::move_to;
use super::*;
use crate::accounts;
use crate::bookings::{BookingService, CreateBookingInput, PostgresBookingStore};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::stays::{Phase, PostgresStayStore};
use crate::testing;
use crate::verification::TEST_PASS_PREFIX;
use crate::web::CurrentUser;

#[derive(Default)]
struct IdentityStub {
    passes: Mutex<Vec<(Uuid, String, DateTime<Utc>)>>,
}

#[async_trait]
impl PassRecorder for IdentityStub {
    async fn record_pass(
        &self,
        account_id: Uuid,
        reference: &str,
        at: DateTime<Utc>,
    ) -> Result<(), BoxError> {
        self.passes
            .lock()
            .unwrap()
            .push((account_id, reference.to_owned(), at));
        Ok(())
    }
}

struct StoreStub {
    booking: Booking,
    moved: Mutex<Vec<Move>>,
}

#[async_trait]
impl Store for StoreStub {
    async fn booking(&self, _: Uuid, _: Uuid) -> Result<Booking, Error> {
        Ok(self.booking.clone())
    }

    async fn move_booking(&self, _: Uuid, _: Uuid, to: &Move) -> Result<(), Error> {
        self.moved.lock().unwrap().push(to.clone());
        Ok(())
    }
}

struct CompleterStub;

#[async_trait]
impl StayCompleter for CompleterStub {
    async fn complete_finished(&self) -> Result<i64, BoxError> {
        Ok(0)
    }
}

fn time_skip(status: &str) -> (Arc<TimeSkipService>, Arc<StoreStub>) {
    let store = Arc::new(StoreStub {
        booking: Booking {
            status: status.to_owned(),
            nights: 2,
            time_zone: "America/New_York".to_owned(),
        },
        moved: Mutex::default(),
    });
    (
        Arc::new(TimeSkipService::new(store.clone(), Arc::new(CompleterStub))),
        store,
    )
}

fn environment<'a>(time_skip: &'a str, testers: &'a str) -> impl Fn(&str) -> String + 'a {
    move |name| match name {
        ENABLED_VARIABLE => time_skip.to_owned(),
        TESTERS_VARIABLE => testers.to_owned(),
        _ => String::new(),
    }
}

#[test]
fn the_switch_is_off_by_default_and_refuses_live_money() {
    let cases = [
        ("unset", "", "sk_test_a", Some(false)),
        ("turned off", "false", "sk_test_a", Some(false)),
        ("off with a live key", "false", "sk_live_a", Some(false)),
        ("not exactly true", "TRUE", "sk_test_a", Some(false)),
        ("padded", " true\n", "sk_test_a", Some(true)),
        ("on with a test key", "true", "sk_test_a", Some(true)),
        ("restricted test key", "true", "rk_test_a", Some(true)),
        ("on with a live key", "true", "sk_live_a", None),
        ("restricted live key", "true", "rk_live_a", None),
        ("on with no key", "true", "", None),
        (
            "test marker in the middle",
            "true",
            "sk_live_sk_test_",
            None,
        ),
    ];
    for (name, value, key, want) in cases {
        match (enabled(environment(value, ""), key), want) {
            (Ok(on), Some(want)) => assert_eq!(on, want, "{name}"),
            (Err(Error::LiveKey), None) => {}
            (got, _) => panic!("{name}: {got:?}"),
        }
    }
}

fn shortcuts(time_skip: &str, testers: &str, key: &str) -> Result<Option<Shortcuts>, Error> {
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://nobody@127.0.0.1:1/none")
        .unwrap();
    Shortcuts::from_lookup(
        environment(time_skip, testers),
        key,
        pool,
        Arc::new(CompleterStub),
        Arc::new(IdentityStub::default()),
    )
}

#[tokio::test]
async fn no_shortcut_is_built_unless_the_switch_is_on_with_a_test_key() {
    for key in ["sk_live_a", "rk_live_a", "sk_test_a", ""] {
        assert!(shortcuts("", "all", key).unwrap().is_none(), "{key}");
    }
    for key in ["sk_live_a", "rk_live_a", ""] {
        assert!(
            matches!(shortcuts("true", "all", key), Err(Error::LiveKey)),
            "{key}"
        );
    }
    let on = shortcuts("true", "", "sk_test_a").unwrap().unwrap();
    assert!(!on.testers.allows(Uuid::new_v4()));
    assert!(matches!(
        shortcuts("", "nonsense", "sk_live_a"),
        Err(Error::InvalidTesters(_))
    ));
}

#[test]
fn checkout_stays_open_even_late_at_night() {
    let booking = Booking {
        status: String::new(),
        nights: 2,
        time_zone: "America/Los_Angeles".to_owned(),
    };
    let late = Los_Angeles
        .with_ymd_and_hms(2026, 11, 28, 23, 30, 0)
        .unwrap()
        .with_timezone(&Utc);
    let to = move_to(Stage::Checkout, &booking, late).unwrap();
    assert_eq!(to.ends_on.to_string(), "2026-11-29");
    assert_eq!(to.check_out_time, "01:30");
    assert_eq!(to.starts_on.to_string(), "2026-11-27");

    let arrival = move_to(
        Stage::Arrival,
        &Booking {
            nights: 1,
            ..booking.clone()
        },
        late,
    )
    .unwrap();
    assert_eq!(arrival.starts_on.to_string(), "2026-11-27");
    assert_eq!(arrival.ends_on.to_string(), "2026-11-29");
    assert_eq!(arrival.check_out_time, "11:00");
    let reviews = move_to(Stage::Reviews, &booking, late).unwrap();
    assert_eq!(reviews.starts_on.to_string(), "2026-11-25");
    assert_eq!(reviews.ends_on.to_string(), "2026-11-27");
}

#[tokio::test]
async fn an_unpaid_booking_cannot_skip_ahead() {
    let (service, store) = time_skip("pending");
    let refused = service
        .skip(Uuid::new_v4(), Uuid::new_v4(), "arrival")
        .await;
    assert!(matches!(refused, Err(Error::StageUnavailable)));
    assert!(store.moved.lock().unwrap().is_empty());
    let stages = service.stages(Uuid::new_v4(), Uuid::new_v4()).await;
    assert!(stages.unwrap().is_empty());
}

fn test_router(testers: Testers, ids: Arc<IdentityStub>) -> Router {
    Router::new()
        .route(
            "/bookings/{booking_id}/time-skip",
            get(time_skip_stages).post(skip_time),
        )
        .with_state(time_skip("completed").0)
        .merge(
            Router::new()
                .route(
                    "/verification/skip",
                    get(id_skip_available).post(skip_id_check),
                )
                .with_state(Arc::new(IdSkipService::new(ids))),
        )
        .route_layer(from_fn_with_state(Arc::new(testers), only_testers))
}

async fn call(
    router: Router,
    method: &str,
    uri: &str,
    account: Option<Uuid>,
    body: &'static str,
) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::from(body))
        .unwrap();
    if let Some(account) = account {
        request.extensions_mut().insert(CurrentUser(account));
    }
    router.oneshot(request).await.unwrap()
}

#[tokio::test]
async fn only_testers_hides_the_shortcut_and_a_tester_can_pass_their_own_id_check() {
    let tester = Uuid::new_v4();
    let testers = Testers::from_lookup(environment("", &tester.to_string())).unwrap();
    let ids = Arc::new(IdentityStub::default());
    let router = test_router(testers, ids.clone());
    let cases = [
        (Some(Uuid::new_v4()), StatusCode::NOT_FOUND),
        (None, StatusCode::UNAUTHORIZED),
    ];
    for (account, want) in cases {
        for method in ["GET", "POST"] {
            let response = call(router.clone(), method, "/verification/skip", account, "").await;
            assert_eq!(response.status(), want, "{method}");
        }
    }
    assert!(ids.passes.lock().unwrap().is_empty());

    for method in ["GET", "POST"] {
        let response = call(
            router.clone(),
            method,
            "/verification/skip",
            Some(tester),
            "",
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    let passes = ids.passes.lock().unwrap();
    assert_eq!(passes.len(), 1);
    assert_eq!(passes[0].0, tester);
    assert!(passes[0].1.starts_with(TEST_PASS_PREFIX));
}

#[tokio::test]
async fn the_time_skip_routes_answer_as_before() {
    let account = Some(Uuid::new_v4());
    let testers = Testers::from_lookup(environment("", "all")).unwrap();
    let router = test_router(testers, Arc::default());
    let uri = format!("/bookings/{}/time-skip", Uuid::new_v4());
    let cases = [
        ("GET", uri.as_str(), "", StatusCode::OK),
        ("GET", "/bookings/nope/time-skip", "", StatusCode::NOT_FOUND),
        ("POST", uri.as_str(), "{}{}", StatusCode::BAD_REQUEST),
        ("POST", uri.as_str(), "null", StatusCode::CONFLICT),
        (
            "POST",
            uri.as_str(),
            r#"{"stage":"arrival"}"#,
            StatusCode::CONFLICT,
        ),
        (
            "POST",
            uri.as_str(),
            r#"{"stage":"reviews"}"#,
            StatusCode::NO_CONTENT,
        ),
    ];
    for (method, uri, body, want) in cases {
        let response = call(router.clone(), method, uri, account, body).await;
        assert_eq!(response.status(), want, "{method} {body}");
    }
}

#[test]
fn unset_testers_allow_nobody() {
    let testers = Testers::from_lookup(environment("", "")).unwrap();
    assert!(!testers.allows(Uuid::new_v4()));
    assert_eq!(testers.describe(), "nobody (set TEST_SKIP_ACCOUNTS)");
}

#[test]
fn all_allows_everyone() {
    let testers = Testers::from_lookup(environment("", "ALL")).unwrap();
    assert!(testers.allows(Uuid::new_v4()));
    assert_eq!(testers.describe(), "every signed-in account");
}

#[test]
fn listed_accounts_only() {
    let listed = Uuid::new_v4();
    let value = format!("user_2abc, {listed}");
    let testers = Testers::from_lookup(environment("", &value)).unwrap();
    assert!(testers.allows(accounts::deterministic_id("user_2abc")));
    assert!(testers.allows(listed));
    assert!(!testers.allows(Uuid::new_v4()));
    assert_eq!(testers.describe(), "2 listed account(s)");
}

#[test]
fn unreadable_testers_are_refused() {
    for value in [
        "alice@example.com",
        "all, user_2abc",
        "00000000-0000-0000-0000-000000000000",
        "not-a-uuid",
    ] {
        let refused = Testers::from_lookup(environment("", value));
        assert!(
            matches!(refused, Err(Error::InvalidTesters(_))),
            "{value:?}"
        );
    }
}

#[tokio::test]
async fn only_the_guest_or_host_can_skip_a_booking_ahead() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(superuser) = testing::superuser_pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let guest = testing::signed_up_account(&pool).await;
    let outsider = testing::signed_up_account(&pool).await;
    let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host,
            CreateListingInput {
                title: "Skip House".to_owned(),
                description: "A complete listing used by the time skip integration test."
                    .to_owned(),
                address: Address {
                    line1: format!("1 Skip Way {}", testing::unique_street_code()),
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
                amenities: vec![Amenity::WIFI],
                ..CreateListingInput::default()
            },
        )
        .await
        .expect("create listing");
    sqlx::query(
        "UPDATE app.listings SET status = 'published', host_name = 'Hana Host' WHERE id = $1",
    )
    .bind(listing.id)
    .execute(&superuser)
    .await
    .unwrap();
    let starts_on = Utc::now().date_naive() + Days::new(20);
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
    sqlx::query("UPDATE app.bookings SET status = 'confirmed' WHERE id = $1")
        .bind(booking.id)
        .execute(&superuser)
        .await
        .unwrap();

    let stay_store = Arc::new(PostgresStayStore::new(pool.clone()));
    let stays = Arc::new(StayService::new(stay_store.clone(), stay_store));
    let service = TimeSkipService::new(
        Arc::new(PostgresTimeSkipStore::new(pool.clone())),
        stays.clone(),
    );
    assert!(matches!(
        service.skip(outsider, booking.id, "arrival").await,
        Err(Error::NotTestBooking)
    ));

    for (stage, actor, phase) in [
        ("arrival", guest, Phase::CheckInOpen),
        ("checkout", guest, Phase::CheckInOpen),
        ("reviews", host, Phase::Completed),
    ] {
        service
            .skip(actor, booking.id, stage)
            .await
            .unwrap_or_else(|error| panic!("skip to {stage}: {error}"));
        let view = stays.stay(guest, booking.id).await.unwrap();
        assert_eq!(view.phase, phase, "after {stage}");
    }
}

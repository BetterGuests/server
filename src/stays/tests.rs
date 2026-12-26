use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::Request;
use axum::routing::{get, put};
use chrono::{DateTime, NaiveDate, TimeDelta, TimeZone, Timelike, Utc};
use tower::ServiceExt;

use super::service::clean_guide;
use super::*;
use crate::testing;
use crate::web::CurrentUser;

struct StubStore {
    record: Mutex<Record>,
    completed: Mutex<u32>,
}

#[async_trait]
impl StayStore for StubStore {
    async fn stay(&self, _: Uuid, _: Uuid) -> Result<Record, Error> {
        Ok(self.record.lock().unwrap().clone())
    }

    async fn check_in(&self, _: Uuid, _: Uuid, at: DateTime<Utc>) -> Result<(), Error> {
        self.record.lock().unwrap().checked_in_at = Some(at);
        Ok(())
    }

    async fn check_out(&self, _: Uuid, _: Uuid, at: DateTime<Utc>) -> Result<(), Error> {
        self.record.lock().unwrap().checked_out_at = Some(at);
        Ok(())
    }

    async fn complete_finished(&self, _: i32) -> Result<i64, Error> {
        *self.completed.lock().unwrap() += 1;
        Ok(0)
    }
}

#[async_trait]
impl GuideStore for StubStore {
    async fn guide(&self, _: Uuid, _: Uuid) -> Result<ArrivalGuide, Error> {
        Ok(ArrivalGuide::default())
    }

    async fn save_guide(
        &self,
        _: Uuid,
        _: Uuid,
        _: &GuideInput,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        Ok(())
    }
}

fn day(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn check_in_utc() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 10, 23, 0, 0).unwrap()
}

fn check_out_utc() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 13, 18, 0, 0).unwrap()
}

fn phoenix_record() -> Record {
    Record {
        booking_id: Uuid::new_v4(),
        listing_id: Uuid::new_v4(),
        listing_title: String::new(),
        guest_id: Uuid::new_v4(),
        host_id: Uuid::new_v4(),
        status: STATUS_CONFIRMED.into(),
        starts_on: day(2026, 12, 10),
        ends_on: day(2026, 12, 13),
        approved_at: None,
        schedule: Schedule {
            check_in_time: "16:00".into(),
            check_out_time: "11:00".into(),
            time_zone: "America/Phoenix".into(),
        },
        checked_in_at: None,
        checked_out_at: None,
        payment_due: false,
        arrival: Some(ArrivalDetails {
            entry_instructions: "Blue door".into(),
            entry_code: "4821".into(),
            ..ArrivalDetails::default()
        }),
        address: Address::default(),
    }
}

fn stub(record: Record) -> Arc<StubStore> {
    Arc::new(StubStore {
        record: Mutex::new(record),
        completed: Mutex::new(0),
    })
}

fn service_at(store: &Arc<StubStore>, now: DateTime<Utc>) -> StayService {
    StayService::with_clock(store.clone(), store.clone(), Arc::new(move || now))
}

#[tokio::test]
async fn only_a_booked_guest_and_the_host_see_the_street_address() {
    for (name, status, as_host, visible) in [
        ("a request not yet answered", "requested", false, false),
        ("approved but unpaid", "pending", false, false),
        ("confirmed weeks before arrival", "confirmed", false, true),
        ("after the stay", "completed", false, true),
        ("cancelled", "cancelled", false, false),
        ("declined", "declined", false, false),
        ("the host at any time", "requested", true, true),
    ] {
        let mut record = phoenix_record();
        record.status = status.into();
        record.address = Address {
            line1: "100 Ocean Ave".into(),
            city: "Santa Monica".into(),
            ..Address::default()
        };
        let actor = if as_host {
            record.host_id
        } else {
            record.guest_id
        };
        let early = check_in_utc() - TimeDelta::days(30);
        let view = service_at(&stub(record), early)
            .stay(actor, Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(view.address.is_some(), visible, "{name}");
    }
}

#[tokio::test]
async fn a_guest_who_has_not_paid_sees_no_address_or_entry_code() {
    for status in [STATUS_CONFIRMED, STATUS_COMPLETED] {
        let mut record = phoenix_record();
        record.status = status.into();
        record.payment_due = true;
        let (guest, host) = (record.guest_id, record.host_id);
        let service = service_at(&stub(record), check_in_utc());
        let seen = service.stay(guest, Uuid::new_v4()).await.unwrap();
        assert_eq!((seen.address, seen.arrival), (None, None), "{status}");
        let own = service.stay(host, Uuid::new_v4()).await.unwrap();
        assert!(own.address.is_some() && own.arrival.is_some(), "{status}");
    }
}

#[test]
fn arrival_details_wait_until_free_cancellation_is_over() {
    let check_in = Utc.with_ymd_and_hms(2027, 1, 10, 22, 0, 0).unwrap();
    let ago = |hours| Some(check_in - TimeDelta::hours(hours));
    let reveal = check_in - ARRIVAL_LEAD_TIME;
    for (name, approved_at, opens) in [
        ("booked long ago", ago(30 * 24), reveal),
        ("never recorded", None, reveal),
        (
            "booked the day before",
            ago(24),
            check_in - TimeDelta::hours(20),
        ),
        ("grace ends exactly as reveal", ago(52), reveal),
        ("booked an hour before check-in", ago(1), check_in),
        ("approved after check-in time", ago(-1), check_in),
    ] {
        assert_eq!(arrival_opens_at(check_in, approved_at), opens, "{name}");
    }
}

#[test]
fn moment_uses_the_listings_time_zone_across_daylight_saving() {
    for (date, want) in [(day(2026, 12, 10), 21), (day(2026, 7, 10), 20)] {
        let at = moment(date, "16:00", "America/New_York").unwrap();
        assert_eq!(at.hour(), want);
    }
}

#[test]
fn moment_settles_skipped_and_repeated_hours_as_the_previous_server_did() {
    let at = |date, clock| moment(date, clock, "America/New_York").unwrap();
    let utc = |month, date, hour, minute| {
        Utc.with_ymd_and_hms(2026, month, date, hour, minute, 0)
            .unwrap()
    };
    assert_eq!(at(day(2026, 3, 8), "02:30"), utc(3, 8, 6, 30));
    assert_eq!(at(day(2026, 11, 1), "01:30"), utc(11, 1, 5, 30));
    assert!(matches!(
        moment(day(2026, 1, 1), "24:00", "America/New_York"),
        Err(Error::UnknownTimeOfDay)
    ));
    assert_eq!(
        moment(day(2026, 1, 1), "16:00", "Mars/Base")
            .unwrap_err()
            .to_string(),
        "load time zone \"Mars/Base\": unknown time zone Mars/Base"
    );
}

#[tokio::test]
async fn guest_stay_through_its_phases() {
    let second = TimeDelta::seconds(1);
    let week = TimeDelta::days(7);
    let hour = TimeDelta::hours(1);
    let (check_in, check_out) = (check_in_utc(), check_out_utc());
    let cases = [
        (
            "a week out",
            check_in - week,
            false,
            Phase::Upcoming,
            [false, false, false],
        ),
        (
            "one second before reveal",
            check_in - ARRIVAL_LEAD_TIME - second,
            false,
            Phase::Upcoming,
            [false, false, false],
        ),
        (
            "reveal opens",
            check_in - ARRIVAL_LEAD_TIME,
            false,
            Phase::ArrivalReady,
            [true, false, false],
        ),
        (
            "check-in time",
            check_in,
            false,
            Phase::CheckInOpen,
            [true, true, false],
        ),
        (
            "in the house",
            check_in + hour,
            true,
            Phase::CheckedIn,
            [true, false, false],
        ),
        (
            "just before checkout opens",
            check_out - CHECK_OUT_LEAD_TIME - second,
            true,
            Phase::CheckedIn,
            [true, false, false],
        ),
        (
            "checkout opens",
            check_out - CHECK_OUT_LEAD_TIME,
            true,
            Phase::CheckedIn,
            [true, false, true],
        ),
        (
            "checkout time passed",
            check_out,
            true,
            Phase::CheckedOut,
            [false, false, false],
        ),
    ];
    for (name, now, checked_in, phase, flags) in cases {
        let mut record = phoenix_record();
        record.checked_in_at = checked_in.then_some(check_in);
        let guest = record.guest_id;
        let view = service_at(&stub(record), now)
            .stay(guest, Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(view.phase, phase, "{name}");
        assert_eq!(
            [
                view.arrival.is_some(),
                view.can_check_in,
                view.can_check_out
            ],
            flags,
            "{name}"
        );
    }
}

#[tokio::test]
async fn unconfirmed_and_cancelled_stays_never_show_the_entry_code() {
    for status in ["requested", "pending", "declined", "cancelled", "completed"] {
        let mut record = phoenix_record();
        record.status = status.into();
        let guest = record.guest_id;
        let view = service_at(&stub(record), check_in_utc())
            .stay(guest, Uuid::new_v4())
            .await
            .unwrap();
        assert!(view.arrival.is_none() && !view.can_check_in, "{status}");
    }
}

#[tokio::test]
async fn check_in_and_out() {
    let record = phoenix_record();
    let (guest, booking) = (record.guest_id, record.booking_id);
    let store = stub(record);
    let clock = Arc::new(Mutex::new(check_in_utc() + TimeDelta::minutes(1)));
    let reading = clock.clone();
    let service = StayService::with_clock(
        store.clone(),
        store.clone(),
        Arc::new(move || *reading.lock().unwrap()),
    );

    assert!(matches!(
        service.check_out(guest, booking).await,
        Err(Error::CheckOutClosed)
    ));
    assert_eq!(
        service.check_in(guest, booking).await.unwrap().phase,
        Phase::CheckedIn
    );
    service.check_in(guest, booking).await.unwrap();
    assert!(matches!(
        service.check_out(guest, booking).await,
        Err(Error::CheckOutClosed)
    ));
    *clock.lock().unwrap() = check_out_utc() - TimeDelta::hours(1);
    let view = service.check_out(guest, booking).await.unwrap();
    assert_eq!(view.phase, Phase::CheckedOut);
    assert_eq!(*store.completed.lock().unwrap(), 1);
}

#[tokio::test]
async fn a_guest_cannot_check_in_until_the_payment_is_paid() {
    let mut record = phoenix_record();
    record.payment_due = true;
    let (guest, booking) = (record.guest_id, record.booking_id);
    let store = stub(record);
    let service = service_at(&store, check_in_utc() + TimeDelta::minutes(1));
    assert!(!service.stay(guest, booking).await.unwrap().can_check_in);
    assert!(matches!(
        service.check_in(guest, booking).await,
        Err(Error::CheckInClosed)
    ));
    store.record.lock().unwrap().payment_due = false;
    let view = service.check_in(guest, booking).await.unwrap();
    assert_eq!(view.phase, Phase::CheckedIn);
}

#[tokio::test]
async fn only_the_guest_checks_in() {
    let record = phoenix_record();
    let (host, booking) = (record.host_id, record.booking_id);
    let refused = service_at(&stub(record), check_in_utc())
        .check_in(host, booking)
        .await;
    assert!(matches!(refused, Err(Error::GuestOnly)));
}

type Breakage = fn(&mut GuideInput);

#[test]
fn arrival_guide_validation() {
    let valid = GuideInput {
        schedule: Schedule {
            check_in_time: "15:00".into(),
            check_out_time: "10:00".into(),
            time_zone: "America/Denver".into(),
        },
        details: ArrivalDetails {
            entry_instructions: "Side gate".into(),
            ..ArrivalDetails::default()
        },
    };
    clean_guide(valid.clone()).unwrap();
    let broken: [(&str, Breakage); 9] = [
        ("unpadded time", |g| {
            g.schedule.check_in_time = "9:00".into()
        }),
        ("not a time", |g| g.schedule.check_out_time = "noon".into()),
        ("unknown zone", |g| {
            g.schedule.time_zone = "Europe/Paris".into()
        }),
        ("check-in too early", |g| {
            g.schedule.check_in_time = "13:59".into()
        }),
        ("check-in too late", |g| {
            g.schedule.check_in_time = "18:01".into()
        }),
        ("checkout too early", |g| {
            g.schedule.check_out_time = "09:59".into()
        }),
        ("checkout too late", |g| {
            g.schedule.check_out_time = "12:01".into()
        }),
        ("no instructions", |g| {
            g.details.entry_instructions = "  ".into()
        }),
        ("code is too long", |g| {
            g.details.entry_code = "\0".repeat(61)
        }),
    ];
    for (name, change) in broken {
        let mut input = valid.clone();
        change(&mut input);
        assert!(
            matches!(clean_guide(input), Err(Error::InvalidGuide(_))),
            "{name}"
        );
    }
}

#[tokio::test]
async fn the_entry_code_hides_once_the_guest_checks_out() {
    let mut record = phoenix_record();
    let out = check_in_utc() + TimeDelta::hours(1);
    record.checked_in_at = Some(check_in_utc());
    record.checked_out_at = Some(out);
    let guest = record.guest_id;
    let view = service_at(&stub(record), out + TimeDelta::minutes(1))
        .stay(guest, Uuid::new_v4())
        .await
        .unwrap();
    assert!(view.arrival.is_none());
}

async fn send(
    app: &Router,
    user: Option<Uuid>,
    method: &str,
    path: &str,
    body: &str,
) -> (u16, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if let Some(user) = user {
        request.extensions_mut().insert(CurrentUser(user));
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

fn app(service: StayService) -> Router {
    Router::new()
        .route("/stays/{booking_id}", get(get_stay))
        .route("/guides/{listing_id}", put(save_guide))
        .with_state(Arc::new(service))
}

#[tokio::test]
async fn responses_keep_their_field_order_and_error_messages() {
    let record = phoenix_record();
    let (guest, booking, listing) = (record.guest_id, record.booking_id, record.listing_id);
    let app = app(service_at(&stub(record), check_in_utc()));
    let path = format!("/stays/{booking}");

    let (status, body) = send(&app, Some(guest), "GET", &path, "").await;
    assert_eq!(status, 200);
    assert_eq!(
        body,
        format!(
            "{{\"booking_id\":\"{booking}\",\"listing_id\":\"{listing}\",\"listing_title\":\"\",\"role\":\"guest\",\"phase\":\"check_in_open\",\"starts_on\":\"2026-12-10\",\"ends_on\":\"2026-12-13\",\"check_in_at\":\"2026-12-10T23:00:00Z\",\"check_out_at\":\"2026-12-13T18:00:00Z\",\"arrival_opens_at\":\"2026-12-08T23:00:00Z\",\"check_out_opens_at\":\"2026-12-13T15:00:00Z\",\"check_in_time\":\"16:00\",\"check_out_time\":\"11:00\",\"time_zone\":\"America/Phoenix\",\"can_check_in\":true,\"can_check_out\":false,\"arrival\":{{\"entry_instructions\":\"Blue door\",\"entry_code\":\"4821\",\"wifi_name\":\"\",\"wifi_password\":\"\",\"checkout_instructions\":\"\"}},\"address\":{{\"line1\":\"\",\"city\":\"\",\"country_code\":\"\"}}}}\n"
        )
    );
    assert_eq!(send(&app, None, "GET", &path, "").await.0, 401);
    assert_eq!(
        send(&app, Some(guest), "GET", "/stays/nope", "").await,
        (404, "{\"error\":\"stay not found\"}\n".into())
    );

    let guide = format!("/guides/{listing}");
    for (body, message) in [
        ("nope", "invalid JSON request"),
        ("[]", "invalid JSON request"),
        (r#"{"extra":1}"#, "invalid JSON request"),
        ("{} {}", "request body must contain one JSON object"),
        (
            "null",
            "invalid arrival guide: check-in and check-out times must look like 16:00",
        ),
    ] {
        let (status, response) = send(&app, Some(guest), "PUT", &guide, body).await;
        assert_eq!(status, 400, "{body}");
        assert_eq!(response, format!("{{\"error\":\"{message}\"}}\n"), "{body}");
    }
    let good = r#"{"check_in_time":"15:00","check_out_time":"11:00","time_zone":"America/Denver","entry_instructions":"Side gate","entry_code":null}"#;
    assert_eq!(send(&app, Some(guest), "PUT", &guide, good).await.0, 200);
}

#[tokio::test]
async fn a_stay_and_its_guide_round_trip_through_the_database() {
    let (Some(pool), Some(admin)) = (testing::pool().await, testing::superuser_pool().await) else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let guest = testing::signed_up_account(&pool).await;
    let listing = Uuid::new_v4();
    let booking = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.listings (id, host_id, title, description, address_line1, city, country_code, latitude, longitude,
             listing_type, property_type, max_guests, minimum_age_to_book, bedrooms, beds, bathrooms, status, created_at, updated_at)
         VALUES ($1, $2, 'Quiet cabin', 'A quiet cabin near the lake.', $3, 'Denver', 'US', 39.7, -104.9,
             'entire_place', 'cabin', 2, 18, 1, 1, 1, 'draft', now(), now())",
    )
    .bind(listing)
    .bind(host)
    .bind(format!("1 {} St", testing::unique_street_code()))
    .execute(&admin)
    .await
    .unwrap();

    let store = Arc::new(PostgresStayStore::new(pool));
    let service = StayService::new(store.clone(), store.clone());
    assert!(!service.guide(host, listing).await.unwrap().saved);
    assert!(matches!(
        service.guide(guest, listing).await,
        Err(Error::ListingNotFound)
    ));
    let input = GuideInput {
        schedule: Schedule {
            check_in_time: "16:00".into(),
            check_out_time: "10:00".into(),
            time_zone: "America/Denver".into(),
        },
        details: ArrivalDetails {
            entry_instructions: "Side gate".into(),
            entry_code: "4821".into(),
            ..ArrivalDetails::default()
        },
    };
    assert!(matches!(
        service.save_guide(guest, listing, input.clone()).await,
        Err(Error::ListingNotFound)
    ));
    let saved = service
        .save_guide(host, listing, input.clone())
        .await
        .unwrap();
    assert!(saved.saved);
    assert_eq!(saved.schedule, input.schedule);
    assert_eq!(saved.details, input.details);

    sqlx::query(
        "UPDATE app.listings SET status = 'published', nightly_price_cents = 10000 WHERE id = $1",
    )
    .bind(listing)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, decided_at)
         VALUES ($1, $2, $3, 'confirmed', (now() AT TIME ZONE 'America/Denver')::date - 1,
             (now() AT TIME ZONE 'America/Denver')::date + 1, now() - interval '10 days')",
    )
    .bind(booking)
    .bind(listing)
    .bind(guest)
    .execute(&admin)
    .await
    .unwrap();

    assert!(matches!(
        service.stay(Uuid::new_v4(), booking).await,
        Err(Error::StayNotFound)
    ));
    let view = service.check_in(guest, booking).await.unwrap();
    assert_eq!(view.phase, Phase::CheckedIn);
    assert_eq!(view.arrival, Some(input.details.clone()));
    assert!(view.checked_in_at.is_some());
    assert!(matches!(
        store.check_out(host, booking, Utc::now()).await,
        Err(Error::CheckOutClosed)
    ));
    store.check_out(guest, booking, Utc::now()).await.unwrap();
    assert_eq!(
        service.stay(host, booking).await.unwrap().phase,
        Phase::CheckedOut
    );
    service.complete_finished().await.unwrap();
    let mut moved = input;
    moved.schedule.check_in_time = "17:00".into();
    let after_completion = service.save_guide(host, listing, moved).await;
    assert!(matches!(after_completion, Err(Error::ScheduleLocked)));
}

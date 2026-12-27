use std::time::Duration;

use serde_json::{Value, json};

use super::*;

fn problem(code: &str) -> Value {
    json!({ "error": { "code": code, "message": "guest@example.com is not valid" } })
}

async fn booking_answered_with(status: u16, body: Value) -> Result<Reservation, Error> {
    let fake = FakeRepull::start().await;
    fake.world().plans.push_back(answers(status, body));
    client_of(&fake)
        .create_reservation(&stay(4_000, 5, 7), "key-1")
        .await
}

#[tokio::test]
async fn each_refusal_becomes_its_own_error() {
    type Expected = fn(&Error) -> bool;
    let cases: [(u16, &str, Expected); 13] = [
        (403, "listing_inactive", |error| {
            matches!(error, Error::ListingInactive)
        }),
        (422, "idempotency_key_reused", |error| {
            matches!(error, Error::KeyReused)
        }),
        (409, "pms_unavailable", |error| {
            matches!(error, Error::DatesTaken)
        }),
        (409, "reservation_dates_taken", |error| {
            matches!(error, Error::DatesTaken)
        }),
        (422, "dates_not_available", |error| {
            matches!(error, Error::DatesTaken)
        }),
        (429, "rate_limit_exceeded", |error| {
            matches!(error, Error::RateLimited { retry_after: None })
        }),
        (429, "daily_limit_exceeded", |error| {
            matches!(error, Error::RateLimited { .. })
        }),
        (401, "invalid_api_key", |error| {
            matches!(error, Error::KeyRefused)
        }),
        (404, "not_found", |error| matches!(error, Error::NotFound)),
        (402, "credits_exhausted", |error| {
            matches!(error, Error::Refused { status: 402, .. })
        }),
        (403, "connection_reauth_required", |error| {
            matches!(error, Error::Refused { status: 403, .. })
        }),
        (
            422,
            "invalid_params",
            |error| matches!(error, Error::Refused { status: 422, code } if code == "invalid_params"),
        ),
        (400, "", |error| {
            matches!(error, Error::Refused { status: 400, .. })
        }),
    ];
    for (status, code, expected) in cases {
        let error = booking_answered_with(status, problem(code))
            .await
            .unwrap_err();
        assert!(expected(&error), "{status} {code}: {error:?}");
        assert!(!format!("{error} {error:?}").contains("example.com"));
    }
}

#[tokio::test]
async fn a_rate_limit_says_how_long_to_wait() {
    let body = json!({ "error": { "code": "rate_limit_exceeded", "retry_after": 60 } });
    let error = booking_answered_with(429, body).await.unwrap_err();
    assert!(matches!(
        error,
        Error::RateLimited { retry_after: Some(wait) } if wait == Duration::from_secs(60)
    ));
}

#[tokio::test]
async fn an_answer_that_may_hide_a_booking_is_never_called_a_refusal() {
    let created = json!({ "id": "210000", "status": "confirmed" });
    for (status, body) in [
        (500, problem("internal_error")),
        (409, problem("idempotency_key_in_use")),
        (408, problem("timeout")),
        (302, json!({})),
        (201, created),
        (201, json!([])),
        (201, Value::Null),
    ] {
        let outcome = booking_answered_with(status, body.clone()).await;
        assert!(
            matches!(outcome, Err(Error::NoClearAnswer(_))),
            "{status} {body}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn an_answer_that_says_the_booking_exists_is_never_called_unclear() {
    for (status, code) in [
        (502, "reservation_created_in_pms_only"),
        (409, "pms_duplicate"),
    ] {
        let outcome = booking_answered_with(status, problem(code)).await;
        assert!(
            matches!(outcome, Err(Error::BookedOutOfSight)),
            "{code}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn a_place_with_an_unknown_keeper_is_not_guessed() {
    let fake = FakeRepull::start().await;
    for body in [
        json!({ "id": "4000" }),
        json!({ "capabilities": { "reservations": { "managedBy": "someone" } } }),
    ] {
        fake.world().plans.push_back(answers(200, body.clone()));
        let outcome = client_of(&fake).is_connected(4_000).await;
        assert!(
            matches!(outcome, Err(Error::NoClearAnswer(_))),
            "{body}: {outcome:?}"
        );
    }
}

#[tokio::test]
async fn a_list_of_bookings_that_goes_on_is_not_taken_as_complete() {
    let fake = FakeRepull::start().await;
    fake.world().plans.push_back(answers(
        200,
        json!({ "data": [], "pagination": { "hasMore": true } }),
    ));
    let outcome = client_of(&fake)
        .reservations_on(4_000, day(5), day(7))
        .await;
    assert!(
        matches!(outcome, Err(Error::NoClearAnswer(_))),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn a_booking_is_read_with_either_name_for_its_place() {
    for place in [
        json!({ "listingId": "4118" }),
        json!({ "propertyId": "4118" }),
        json!({ "propertyId": 4118 }),
        json!({ "listingId": "4118", "propertyId": "4118" }),
        json!({ "listingId": null, "propertyId": "4118" }),
    ] {
        let mut booking = json!({
            "id": "215708",
            "checkIn": "2027-03-01",
            "checkOut": "2027-03-04",
            "status": "confirmed",
            "totalPrice": "880.50"
        });
        for (name, id) in place.as_object().unwrap() {
            booking[name] = id.clone();
        }
        for body in [booking.clone(), json!({ "data": booking })] {
            let fake = FakeRepull::start().await;
            fake.world().plans.push_back(answers(200, body.clone()));
            let read = client_of(&fake).reservation(215_708).await.unwrap();
            assert_eq!((read.id, read.place_id), (215_708, 4_118), "{body}");
            assert_eq!(read.total_cents, Some(88_050));
        }
    }
}

#[tokio::test]
async fn the_cleaning_fee_is_read_or_left_unknown_but_never_guessed() {
    let line = |name: &str, kind: &str, amount: Value| json!({ "name": name, "type": kind, "amount": amount });
    let guest = |fees: Value| json!({ "guest": { "fees": fees } });
    let pet = line("Pet fee", "pet", json!(20));
    for (money, cleaning, listed) in [
        (
            guest(json!([line("Cleaning Fee", "cleaning", json!(150))])),
            Some(15_000),
            false,
        ),
        (
            guest(json!([line("Turnover", "cleaning", json!("150.55")), pet])),
            Some(15_055),
            false,
        ),
        (
            guest(json!([line("Housekeeping", "custom", json!(90)), pet])),
            Some(9_000),
            false,
        ),
        (
            json!({ "breakdown": { "cleaningFee": 150 } }),
            Some(15_000),
            false,
        ),
        (guest(json!([pet])), None, true),
        (
            guest(json!([line("Cleaning Fee", "cleaning", Value::Null), pet])),
            None,
            false,
        ),
        (guest(json!([])), None, false),
        (guest(json!([{ "name": 7, "type": [] }])), None, false),
        (json!({ "guest": "none", "breakdown": 4 }), None, false),
        (json!({}), None, false),
    ] {
        let mut financials = money;
        financials["totalPrice"] = json!(1_076.10);
        let fake = FakeRepull::start().await;
        fake.world().plans.push_back(answers(
            200,
            json!({
                "id": "215708",
                "listingId": "4118",
                "checkIn": "2027-02-01",
                "checkOut": "2027-02-08",
                "status": "confirmed",
                "financials": financials
            }),
        ));
        let read = client_of(&fake).reservation(215_708).await.unwrap();
        assert_eq!(read.total_cents, Some(107_610), "{financials}");
        assert_eq!(
            (read.cleaning_cents, read.fees_listed),
            (cleaning, listed),
            "{financials}"
        );
    }
}

#[tokio::test]
async fn a_place_connected_to_a_channel_shows_it_before_anything_is_published() {
    let fake = FakeRepull::start().await;
    let rows = json!({ "data": [
        { "id": "1", "status": "active", "channels": [], "accounts": [{ "provider": "airbnb" }] },
        { "id": "2", "status": "active", "channels": ["airbnb"], "accounts": [{ "provider": "airbnb" }] },
        { "id": "3", "status": "active", "channels": [] }
    ] });
    fake.world().plans.push_back(answers(200, rows));
    let places = client_of(&fake).all_properties().await.unwrap();
    let channels: Vec<_> = places
        .iter()
        .map(|place| place.channels.join(","))
        .collect();
    assert_eq!(channels, ["airbnb", "airbnb", ""]);
}

#[tokio::test]
async fn a_cancelled_booking_is_known_in_either_spelling() {
    for spelling in ["cancelled", "canceled", "CANCELED"] {
        let fake = FakeRepull::start().await;
        let booking = json!({
            "id": "215708",
            "listingId": "4118",
            "checkIn": "2027-03-01",
            "checkOut": "2027-03-04",
            "status": spelling
        });
        fake.world().plans.push_back(answers(200, booking));
        let read = client_of(&fake).reservation(215_708).await.unwrap();
        assert_eq!(read.status, ReservationStatus::Cancelled, "{spelling}");
    }
}

#[tokio::test]
async fn an_unfinished_cancel_or_hide_is_not_called_done() {
    let fake = FakeRepull::start().await;
    let client = client_of(&fake);
    fake.world()
        .plans
        .push_back(answers(200, json!({ "id": "1", "status": "confirmed" })));
    let cancelled = client.cancel_reservation(1, "test").await;
    assert!(matches!(cancelled, Err(Error::NoClearAnswer(_))));
    fake.world()
        .plans
        .push_back(answers(200, json!({ "id": "1", "active": true })));
    let hidden = client.deactivate_listing(1).await;
    assert!(matches!(hidden, Err(Error::NoClearAnswer(_))));
}

#[tokio::test]
async fn a_night_without_an_answer_about_being_open_is_closed() {
    let fake = FakeRepull::start().await;
    fake.world().plans.push_back(answers(
        200,
        json!({ "days": [{ "date": "2027-03-01", "available": null, "price": null }] }),
    ));
    let nights = client_of(&fake)
        .availability(4_000, day(1), day(2))
        .await
        .unwrap();
    assert!(!nights[0].available);
    assert_eq!(nights[0].price_cents, None);
}

#[tokio::test]
async fn no_error_ever_shows_the_key() {
    const SECRET: &str = "sk_live_never_show_this";
    let fake = FakeRepull::start().await;
    let client = client_with_key(&fake.url, SECRET);
    let echo = |status: u16| {
        (
            status,
            json!({ "error": { "code": SECRET, "message": SECRET, "value_received": SECRET } }),
        )
    };
    let mut errors = vec![client.active_properties().await.unwrap_err()];
    assert!(matches!(errors[0], Error::KeyRefused));
    let unreachable = client_with_key("http://127.0.0.1:1", SECRET);
    errors.push(unreachable.active_properties().await.unwrap_err());
    for (status, body) in [400, 403, 409, 422, 429, 500, 502].map(echo) {
        let (url, _server) = echo_server(status, body).await;
        let echoed = client_with_key(&url, SECRET).active_properties().await;
        errors.push(echoed.unwrap_err());
    }
    for error in errors {
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains(SECRET), "{shown}");
    }
}

struct StopOnDrop(tokio::task::JoinHandle<()>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn echo_server(status: u16, body: Value) -> (String, StopOnDrop) {
    let router = axum::Router::new().fallback(move || {
        let body = body.clone();
        async move {
            (
                axum::http::StatusCode::from_u16(status).unwrap(),
                axum::Json(body),
            )
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, StopOnDrop(server))
}

use axum::extract::{Path, State};

use super::*;
use crate::availability::{self, BookedRange};
use crate::third_party_integrations::pms::{HospitableBookings, StayRule};

fn day(date: NaiveDate) -> Value {
    json!({
        "date": date.to_string(),
        "day": "SUNDAY",
        "min_stay": 2,
        "status": {"reason": "AVAILABLE", "available": true, "source_type": null},
        "price": {"amount": 26460, "currency": "USD", "formatted": "$264.60"},
        "closed_for_checkin": false,
        "closed_for_checkout": false
    })
}

fn january(change: impl Fn(u32, &mut Value)) -> Value {
    let days: Vec<Value> = (1..=31)
        .map(|number| {
            let mut value = day(date(1, number));
            change(number, &mut value);
            value
        })
        .collect();
    json!({"data": {"listing_id": PROPERTY, "days": days}})
}

async fn hospitable(calendar: Result<Value, StatusCode>) -> (String, Log) {
    serve(move |seen| {
        if seen.path.ends_with("/calendar") {
            match &calendar {
                Ok(calendar) => answer(StatusCode::OK, calendar.clone()),
                Err(status) => answer(*status, json!({"message": "no"})),
            }
        } else {
            answer(StatusCode::OK, real_reply())
        }
    })
    .await
}

fn paths(log: &Log) -> Vec<String> {
    let seen = log.lock().unwrap();
    seen.iter()
        .filter_map(|seen| seen.path.rsplit('/').next().map(str::to_owned))
        .collect()
}

fn calendars(links: &LinksStub, address: &str) -> Arc<HostCalendars> {
    let links = || Arc::new(LinksStub(links.0.clone()));
    let bookings = HospitableBookings::new(
        Arc::new(HospitableSource::new("", "").with_base_url(address)),
        Arc::new(TokensStub::holding("host-token", "renewed-token")),
        links(),
    );
    Arc::new(HostCalendars::new(links(), bookings).with_clock(Arc::new(new_year)))
}

async fn quoted(
    calendar: Result<Value, StatusCode>,
    change: impl FnOnce(&mut Stay),
) -> (Result<CheckoutQuote, Error>, Vec<String>) {
    let world = World::new();
    let (address, log) = hospitable(calendar).await;
    let (guest, mut stay) = (world.guest, world.stay());
    change(&mut stay);
    let calendars = calendars(&world.links, &address);
    let service = world
        .service(
            Arc::new(TokensStub::holding("host-token", "renewed-token")),
            &address,
        )
        .with_calendars(calendars);
    let quote = service.quote(guest, stay, Purpose::PriceView).await;
    (quote, paths(&log))
}

#[tokio::test]
async fn a_quote_lists_the_price_of_each_night_when_they_add_up() {
    let (quote, asked) = quoted(
        Ok(january(|number, day| {
            if number == 11 {
                day["price"]["amount"] = json!(30000);
            }
            if number == 12 {
                day["price"]["amount"] = json!(22920);
            }
        })),
        |_| {},
    )
    .await;
    let quote = quote.unwrap();
    let nights: Vec<(NaiveDate, i64)> = quote
        .nights
        .iter()
        .map(|night| (night.date, night.amount_cents))
        .collect();
    assert_eq!(
        nights,
        [
            (date(1, 10), 26460),
            (date(1, 11), 30000),
            (date(1, 12), 22920)
        ]
    );
    assert_eq!(quote.total_cents, 121322);
    assert_eq!(asked, ["calendar", "quote"]);
}

#[tokio::test]
async fn nightly_prices_that_disagree_with_the_quote_or_are_missing_are_left_out() {
    let changes: [fn(u32, &mut Value); 3] = [
        |number, day| {
            if number == 11 {
                day["price"]["amount"] = json!(26461);
            }
        },
        |number, day| {
            if number == 11 {
                day["price"] = json!({});
            }
        },
        |_, day| day["price"]["currency"] = json!("EUR"),
    ];
    for change in changes {
        let (quote, _) = quoted(Ok(january(change)), |_| {}).await;
        let quote = quote.unwrap();
        assert!(quote.nights.is_empty(), "{:?}", quote.nights);
        assert_eq!(quote.total_cents, 121322);
    }
}

#[tokio::test]
async fn a_calendar_that_cannot_be_read_does_not_stop_the_quote() {
    for status in [StatusCode::FORBIDDEN, StatusCode::INTERNAL_SERVER_ERROR] {
        let (quote, asked) = quoted(Err(status), |_| {}).await;
        assert!(quote.unwrap().nights.is_empty());
        assert_eq!(asked, ["calendar", "quote"]);
    }
}

#[tokio::test]
async fn each_rule_in_the_hosts_calendar_gives_its_own_reason() {
    type Change = fn(u32, &mut Value);
    let blocked = |source: &'static str| {
        move |number: u32, day: &mut Value| {
            if number == 11 {
                day["status"] =
                    json!({"reason": "BLOCKED", "available": false, "source_type": source});
            }
        }
    };
    let cases: [(Change, StayRule); 3] = [
        (
            |number, day| {
                if number == 10 {
                    day["min_stay"] = json!(5);
                }
            },
            StayRule::TooShort(Some(5)),
        ),
        (
            |number, day| day["closed_for_checkin"] = json!(number == 10),
            StayRule::NoArrivals,
        ),
        (
            |number, day| day["closed_for_checkout"] = json!(number == 13),
            StayRule::NoDepartures,
        ),
    ];
    let mut calendars: Vec<(Value, StayRule)> = cases
        .into_iter()
        .map(|(change, rule)| (january(change), rule))
        .collect();
    for (source, rule) in [
        ("ADVANCED_NOTICE", StayRule::ShortNotice),
        ("AVAILABILITY_WINDOW", StayRule::NotOpenYet),
        ("USER", StayRule::Closed),
    ] {
        calendars.push((january(blocked(source)), rule));
    }
    for (calendar, rule) in calendars {
        let (quote, asked) = quoted(Ok(calendar), |_| {}).await;
        assert!(
            matches!(&quote, Err(Error::AgainstRule(found)) if *found == rule),
            "{rule:?}: {quote:?}"
        );
        assert_eq!(asked, ["calendar"]);
    }

    let reserved = january(|number, day| {
        if number == 11 {
            day["status"] = json!({"reason": "RESERVED", "available": false});
        }
    });
    let (quote, _) = quoted(Ok(reserved), |_| {}).await;
    assert!(matches!(quote, Err(Error::DatesUnavailable)), "{quote:?}");
}

#[tokio::test]
async fn a_night_that_starts_on_the_checkout_day_does_not_matter() {
    let calendar = january(|number, day| {
        if number == 13 {
            day["status"] = json!({"reason": "RESERVED", "available": false});
            day["min_stay"] = json!(9);
        }
        if number == 11 {
            day["min_stay"] = json!(9);
            day["closed_for_checkin"] = json!(true);
        }
    });
    let (quote, _) = quoted(Ok(calendar), |_| {}).await;
    assert!(quote.is_ok(), "{quote:?}");
}

#[tokio::test]
async fn the_hosts_own_link_is_withheld_from_a_stay_the_calendar_refuses() {
    let mut world = World::new();
    if let Some(row) = &mut world.listing_row {
        row.booking_url = Some("https://acme.example.com/12".to_owned());
    }
    let (address, _) = hospitable(Ok(january(|_, _| {}))).await;
    let (guest, stay, visits) = (world.guest, world.stay(), world.visits.clone());
    let service = BookingLinkService::new(
        Arc::new(ListingsStub {
            row: world.listing_row.clone(),
            dates_taken: false,
            visits: visits.clone(),
        }),
        world.screening.clone(),
    )
    .with_clock(Arc::new(new_year))
    .with_calendars(calendars(&world.links, &address));

    let one_night = Stay {
        ends_on: date(1, 11),
        ..stay
    };
    let refused = service.open(guest, one_night).await;
    assert!(matches!(
        refused,
        Err(Error::AgainstRule(StayRule::TooShort(Some(2))))
    ));
    assert!(visits.lock().unwrap().is_empty());
    assert!(service.open(guest, stay).await.is_ok());
    assert_eq!(visits.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_hosts_own_link_is_withheld_while_the_calendar_cannot_be_read() {
    let mut world = World::new();
    if let Some(row) = &mut world.listing_row {
        row.booking_url = Some("https://acme.example.com/12".to_owned());
    }
    let (address, _) = hospitable(Err(StatusCode::INTERNAL_SERVER_ERROR)).await;
    let (guest, stay, visits) = (world.guest, world.stay(), world.visits.clone());
    let service = BookingLinkService::new(
        Arc::new(ListingsStub {
            row: world.listing_row.clone(),
            dates_taken: false,
            visits: visits.clone(),
        }),
        world.screening.clone(),
    )
    .with_clock(Arc::new(new_year))
    .with_calendars(calendars(&world.links, &address));
    assert!(matches!(
        service.open(guest, stay).await,
        Err(Error::ProviderBusy)
    ));
    assert!(visits.lock().unwrap().is_empty());
}

struct Published(bool);

#[async_trait]
impl availability::Reader for Published {
    async fn booked_ranges(&self, _: Uuid) -> Result<Vec<BookedRange>, availability::Error> {
        if self.0 {
            Ok(Vec::new())
        } else {
            Err(availability::Error::ListingNotFound)
        }
    }
}

async fn shown(published: bool, listing: Uuid, calendars: Arc<HostCalendars>) -> (u16, Value) {
    let rules: Arc<dyn HostRules> = Arc::new(HostRulesService::new(
        Arc::new(Published(published)),
        calendars,
    ));
    let response = stay_rules(State(rules), Path(listing.to_string())).await;
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn anyone_can_read_the_rules_of_a_published_place_and_hospitable_is_asked_once() {
    let world = World::new();
    let (address, log) = hospitable(Ok(january(|number, day| {
        if number == 2 {
            day["status"] = json!({"reason": "RESERVED", "available": false});
            day["reservation_code"] = json!("HMSECRET12");
            day["price"] = Value::Null;
            day["min_stay"] = Value::Null;
        }
    })))
    .await;
    let calendars = calendars(&world.links, &address);

    let (status, body) = shown(true, world.listing, calendars.clone()).await;
    let again = shown(true, world.listing, calendars.clone()).await;

    assert_eq!(status, 200);
    assert_eq!(again.1, body);
    let mut asked = paths(&log);
    asked.sort();
    assert_eq!(asked, [PROPERTY, "calendar"]);
    assert_eq!(body["connected"], json!(true));
    assert_eq!(body["currency"], json!("USD"));
    assert_eq!(body["days"].as_array().unwrap().len(), 31);
    assert_eq!(
        body["days"][0],
        json!({
            "date": "2027-01-01",
            "night": "open",
            "minimum_nights": 2,
            "arrivals": true,
            "departures": true,
            "price_cents": 26460
        })
    );
    assert_eq!(body["days"][1]["night"], json!("booked"));
    assert_eq!(body["days"][1]["minimum_nights"], json!(1));
    assert!(!body.to_string().contains("HMSECRET12"));

    let (status, _) = shown(false, world.listing, calendars.clone()).await;
    assert_eq!(status, 404);
    let (status, body) = shown(true, Uuid::new_v4(), calendars).await;
    assert_eq!(
        (status, body),
        (200, json!({"connected": false, "currency": "", "days": []}))
    );
}

#[tokio::test]
async fn an_unreadable_calendar_still_says_the_place_is_connected() {
    let world = World::new();
    let (address, log) = hospitable(Err(StatusCode::FORBIDDEN)).await;
    let calendars = calendars(&world.links, &address);
    for _ in 0..2 {
        let (status, body) = shown(true, world.listing, calendars.clone()).await;
        assert_eq!(
            (status, body),
            (200, json!({"connected": true, "currency": "", "days": []}))
        );
    }
    let mut asked = paths(&log);
    asked.sort();
    assert_eq!(asked, [PROPERTY, "calendar"]);
}

async fn airbnb_in_the_rules(property: Value) -> Value {
    let world = World::new();
    let (address, _) = serve(move |seen| {
        let reply = if seen.path.ends_with("/calendar") {
            january(|_, _| {})
        } else {
            property.clone()
        };
        answer(StatusCode::OK, reply)
    })
    .await;
    let (status, body) = shown(true, world.listing, calendars(&world.links, &address)).await;
    assert_eq!(status, 200);
    assert_eq!(body["days"].as_array().unwrap().len(), 31);
    body["airbnb"].clone()
}

#[tokio::test]
async fn the_rules_carry_the_airbnb_link_and_markup_hospitable_knows() {
    for amount in ["markup", "value"] {
        let airbnb = airbnb_in_the_rules(json!({"data": {
            "listings": [
                {"platform": "booking", "platform_id": "7"},
                {"platform": "airbnb", "platform_id": "24488", "platform_email": "host@example.com"}
            ],
            "bookings": {"listing_markups": [
                {"platform": "booking", "type": "percent", amount: 20},
                {"platform": "airbnb", "type": "percent", amount: 15.5},
                {"platform": "direct", "type": "percent", amount: -5}
            ]}
        }}))
        .await;
        assert_eq!(
            airbnb,
            json!({
                "url": "https://www.airbnb.com/rooms/24488",
                "markup_bps": 1550,
                "direct_markup_bps": -500
            })
        );
    }
}

#[tokio::test]
async fn no_airbnb_price_is_made_up_when_hospitable_leaves_something_out() {
    let listings = json!([{"platform": "airbnb", "platform_id": "24488"}]);
    let markups = json!({"listing_markups": [
        {"platform": "airbnb", "type": "percent", "markup": 15}
    ]});
    for property in [
        json!({"data": {"bookings": markups}}),
        json!({"data": {"listings": listings}}),
        json!({"data": {"listings": listings, "bookings": {"listing_markups": null}}}),
        json!({"data": {
            "listings": [{"platform": "airbnb", "platform_id": "x/../1"}],
            "bookings": markups
        }}),
    ] {
        assert_eq!(airbnb_in_the_rules(property).await, Value::Null);
    }
}

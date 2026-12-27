use chrono::TimeDelta;
use url::Url;

use super::*;
use crate::pricing::DirectCheckout;
use crate::third_party_integrations::pms::{App, SignInService, SignIns};

fn kept_token() -> Arc<TokensStub> {
    Arc::new(TokensStub::holding("host-token", "renewed-token"))
}

async fn hospitable_answering(status: StatusCode, body: Value) -> (String, Log) {
    serve(move |_| answer(status, body.clone())).await
}

fn line(kind: LineKind, label: &str, amount_cents: i64) -> Line {
    Line {
        kind,
        label: label.to_owned(),
        amount_cents,
    }
}

#[tokio::test]
async fn a_price_view_becomes_stay_fee_and_tax_lines_and_sends_no_guest_details() {
    let world = World::new();
    let (guest, stay) = (world.guest, world.stay());
    let screening = world.screening.clone();
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;
    let service = world.service(kept_token(), &address);

    let quote = service
        .quote(guest, stay, Purpose::PriceView)
        .await
        .unwrap();

    assert_eq!(
        quote,
        CheckoutQuote {
            quote_id: "quote-1".to_owned(),
            booking_url: BOOKING_URL.to_owned(),
            currency: "USD".to_owned(),
            lines: vec![
                line(LineKind::Stay, "3 nights", 79380),
                line(LineKind::Fee, "Cleaning fee", 23000),
                line(LineKind::Tax, "State lodging tax", 11262),
                line(LineKind::Tax, "County lodging tax", 3072),
                line(LineKind::Tax, "State sales tax", 4096),
                line(LineKind::Tax, "County sales tax", 512),
            ],
            nights: Vec::new(),
            total_cents: 121322,
            booking_email: None,
        }
    );
    let seen = log.lock().unwrap()[0].clone();
    assert_eq!(seen.path, format!("/v2/properties/{PROPERTY}/quote"));
    assert_eq!(seen.authorization, "Bearer host-token");
    assert_eq!(
        seen.body,
        json!({
            "checkin_date": "2027-01-10",
            "checkout_date": "2027-01-13",
            "guests": {"adults": 2, "children": 0, "infants": 0, "pets": 0}
        })
    );
    assert_eq!(screening.screened(), 0);
}

#[tokio::test]
async fn reserving_screens_the_guest_first_and_then_sends_their_details() {
    let world = World::new();
    let visits = world.visits.clone();
    let (guest, listing, stay) = (world.guest, world.listing, world.stay());
    let screening = world.screening.clone();
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;

    let quote = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::Reserve)
        .await
        .unwrap();

    assert_eq!(quote.total_cents, 121322);
    assert_eq!(
        *visits.lock().unwrap(),
        [(guest, stay, Some(23_000), Some(maria().email))]
    );
    assert_eq!(
        *screening.screened.lock().unwrap(),
        [(guest, listing, date(1, 10), date(1, 13))]
    );
    let seen = log.lock().unwrap()[0].clone();
    assert_eq!(
        seen.body["guest_details"],
        json!({
            "first_name": "Maria",
            "last_name": "Santos",
            "email": "maria@example.test",
            "phone": "+15551234567"
        })
    );
}

#[tokio::test]
async fn a_guest_the_booking_gate_refuses_never_reaches_hospitable() {
    let refusals: [fn() -> bookings::Error; 3] = [
        || bookings::Error::StepsRequired(vec!["phone".to_owned()]),
        || bookings::Error::VerificationRequired,
        || bookings::Error::BookingRefused,
    ];
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;
    for refusal in refusals {
        let mut world = World::new();
        world.screening = Arc::new(ScreeningStub::refusing(refusal));
        let (guest, stay) = (world.guest, world.stay());
        let refused = world
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::Reserve)
            .await
            .unwrap_err();
        assert!(
            matches!(&refused, Error::Screening(error) if error.to_string() == refusal().to_string()),
            "{refused:?}"
        );
    }
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_price_view_is_not_screened_even_for_a_guest_the_gate_would_refuse() {
    let mut world = World::new();
    world.screening = Arc::new(ScreeningStub::refusing(|| bookings::Error::BookingRefused));
    let screening = world.screening.clone();
    let (guest, stay) = (world.guest, world.stay());
    let (address, _) = hospitable_answering(StatusCode::OK, real_reply()).await;

    let quote = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::PriceView)
        .await;

    assert!(quote.is_ok(), "{quote:?}");
    assert_eq!(screening.screened(), 0);
}

#[tokio::test]
async fn reserving_dates_already_taken_here_is_refused_before_hospitable_is_asked() {
    let mut world = World::new();
    world.dates_taken = true;
    let (guest, stay) = (world.guest, world.stay());
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;

    let refused = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::Reserve)
        .await;

    assert!(
        matches!(refused, Err(Error::DatesUnavailable)),
        "{refused:?}"
    );
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn guest_details_hospitable_refuses_are_dropped_and_the_quote_asked_once_more() {
    let world = World::new();
    let (guest, stay) = (world.guest, world.stay());
    let (address, log) = serve(|seen| {
        if seen.body.get("guest_details").is_some() {
            answer(
                StatusCode::BAD_REQUEST,
                json!({
                    "status_code": 400,
                    "reason_phrase": "The guest details.email must be a valid email address.",
                    "errors": {"guest_details.email": ["The guest details.email must be a valid email address."]}
                }),
            )
        } else {
            answer(StatusCode::OK, real_reply())
        }
    })
    .await;

    let quote = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::Reserve)
        .await
        .unwrap();

    assert_eq!(quote.total_cents, 121322);
    let sent: Vec<bool> = log
        .lock()
        .unwrap()
        .iter()
        .map(|seen| seen.body.get("guest_details").is_some())
        .collect();
    assert_eq!(sent, [true, false]);
}

#[tokio::test]
async fn lines_come_in_stay_fee_discount_tax_order_and_the_total_is_never_recomputed() {
    let world = World::new();
    let (guest, mut stay) = (world.guest, world.stay());
    stay.ends_on = date(1, 11);
    let mut body = real_reply();
    body["data"]["financials"]["discounts"] = json!([{"amount": 4000, "label": "Last minute"}]);
    body["data"]["financials"]["totals"]["total"] = json!([{"amount": 117322}]);
    let (address, _) = hospitable_answering(StatusCode::OK, body).await;

    let quote = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::PriceView)
        .await
        .unwrap();

    let kinds: Vec<LineKind> = quote.lines.iter().map(|line| line.kind).collect();
    assert_eq!(
        kinds,
        [
            LineKind::Stay,
            LineKind::Fee,
            LineKind::Discount,
            LineKind::Tax,
            LineKind::Tax,
            LineKind::Tax,
            LineKind::Tax
        ]
    );
    assert_eq!(quote.lines[0].label, "1 night");
    assert_eq!(
        quote.lines[2],
        line(LineKind::Discount, "Last minute", -4000)
    );
    assert_eq!(quote.total_cents, 117322);
}

#[tokio::test]
async fn a_refused_token_is_renewed_once_and_the_quote_is_asked_again() {
    let world = World::new();
    let (guest, stay) = (world.guest, world.stay());
    let (address, log) = serve(|seen| {
        if seen.authorization == "Bearer renewed-token" {
            answer(StatusCode::OK, real_reply())
        } else {
            answer(
                StatusCode::UNAUTHORIZED,
                json!({"message": "Unauthenticated."}),
            )
        }
    })
    .await;
    let tokens = kept_token();

    let quote = world
        .service(tokens.clone(), &address)
        .quote(guest, stay, Purpose::PriceView)
        .await
        .unwrap();

    assert_eq!(quote.total_cents, 121322);
    assert_eq!(*tokens.renewals.lock().unwrap(), ["host-token"]);
    let used: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .map(|seen| seen.authorization.clone())
        .collect();
    assert_eq!(used, ["Bearer host-token", "Bearer renewed-token"]);
}

#[tokio::test]
async fn a_token_refused_twice_means_the_place_cannot_take_direct_bookings() {
    let world = World::new();
    let (guest, stay) = (world.guest, world.stay());
    let (address, log) = hospitable_answering(StatusCode::UNAUTHORIZED, json!({})).await;

    let refused = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::PriceView)
        .await;

    assert!(matches!(refused, Err(Error::DirectBookingUnavailable(_))));
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn an_expired_sign_in_is_refreshed_with_hospitable_before_quoting() {
    let world = World::new();
    let (host, guest, stay) = (world.host, world.guest, world.stay());
    let (address, log) = serve(|seen| match seen.path.as_str() {
        "/oauth/token" if seen.body["grant_type"] == "authorization_code" => answer(
            StatusCode::OK,
            json!({"access_token": "first", "refresh_token": "refresh-1", "expires_in": 43200}),
        ),
        "/oauth/token" if seen.body["refresh_token"] == "refresh-1" => answer(
            StatusCode::OK,
            json!({"access_token": "second", "refresh_token": "refresh-2", "expires_in": 43200}),
        ),
        "/oauth/token" => answer(StatusCode::UNAUTHORIZED, json!({})),
        _ if seen.authorization == "Bearer second" => answer(StatusCode::OK, real_reply()),
        _ => answer(StatusCode::UNAUTHORIZED, json!({})),
    })
    .await;
    let hospitable = Arc::new(
        HospitableSource::new("client", "secret")
            .with_base_url(&address)
            .with_auth_url(&address),
    );
    let mut sign_ins = SignInService::new(&[App {
        provider: ProviderName::HOSPITABLE,
        client_secret: "secret".to_owned(),
        authorizer: hospitable,
        source: None,
        quoter: None,
    }])
    .with_vault(Arc::new(MemoryVault::default()));
    let start = sign_ins.start(host, &ProviderName::HOSPITABLE).unwrap();
    let state = Url::parse(&start)
        .unwrap()
        .query_pairs()
        .find(|(name, _)| name == "state")
        .unwrap()
        .1
        .into_owned();
    sign_ins
        .finish(host, &ProviderName::HOSPITABLE, "code", &state)
        .await
        .unwrap();
    let later = Utc::now() + TimeDelta::hours(13);
    sign_ins.set_clock(move || later);

    let quote = world
        .service(Arc::new(sign_ins), &address)
        .quote(guest, stay, Purpose::PriceView)
        .await
        .unwrap();

    assert_eq!(quote.total_cents, 121322);
    let quotes: Vec<String> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|seen| seen.path.ends_with("/quote"))
        .map(|seen| seen.authorization.clone())
        .collect();
    assert_eq!(quotes, ["Bearer second"]);
}

#[tokio::test]
async fn a_host_without_a_kept_sign_in_cannot_take_direct_bookings() {
    let world = World::new();
    let (guest, stay) = (world.guest, world.stay());
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;
    let tokens = Arc::new(TokensStub {
        kept: None,
        renewed: "",
        renewals: Mutex::default(),
    });

    let refused = world
        .service(tokens, &address)
        .quote(guest, stay, Purpose::PriceView)
        .await;

    assert!(matches!(
        refused,
        Err(Error::DirectBookingUnavailable(pms::Error::SignInExpired))
    ));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_place_not_linked_to_hospitable_is_not_found() {
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;
    let unlinked = World::new();
    let (guest, mut stay) = (unlinked.guest, unlinked.stay());
    stay.listing_id = Uuid::new_v4();
    assert!(matches!(
        unlinked
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::PriceView)
            .await,
        Err(Error::ListingNotFound)
    ));

    let mut elsewhere = World::new();
    let (guest, stay) = (elsewhere.guest, elsewhere.stay());
    elsewhere
        .links
        .0
        .get_mut(&stay.listing_id)
        .unwrap()
        .provider = ProviderName::LODGIFY;
    assert!(matches!(
        elsewhere
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::PriceView)
            .await,
        Err(Error::ListingNotFound)
    ));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dates_hospitable_says_are_taken_are_reported_as_taken() {
    for (status, body) in [
        (StatusCode::CONFLICT, json!({})),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"errors": {"checkin_date": ["already booked"]}}),
        ),
    ] {
        let world = World::new();
        let (guest, stay) = (world.guest, world.stay());
        let (address, _) = hospitable_answering(status, body).await;
        let refused = world
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::PriceView)
            .await;
        assert!(matches!(refused, Err(Error::DatesUnavailable)), "{status}");
    }
}

#[tokio::test]
async fn hospitable_refusals_map_to_closed_busy_or_failed() {
    type Expected = fn(&Error) -> bool;
    let cases: [(StatusCode, Expected); 5] = [
        (StatusCode::NOT_FOUND, |error| {
            matches!(error, Error::DirectBookingUnavailable(_))
        }),
        (StatusCode::FORBIDDEN, |error| {
            matches!(error, Error::DirectBookingUnavailable(_))
        }),
        (StatusCode::UNPROCESSABLE_ENTITY, |error| {
            matches!(error, Error::DirectBookingUnavailable(_))
        }),
        (StatusCode::TOO_MANY_REQUESTS, |error| {
            matches!(error, Error::ProviderBusy)
        }),
        (StatusCode::BAD_GATEWAY, |error| {
            matches!(error, Error::ProviderFailed(_))
        }),
    ];
    for (status, expected) in cases {
        let world = World::new();
        let (guest, stay) = (world.guest, world.stay());
        let (address, _) = hospitable_answering(status, json!({"message": "nope"})).await;
        let refused = world
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::PriceView)
            .await
            .unwrap_err();
        assert!(expected(&refused), "{status}: {refused:?}");
    }
}

#[tokio::test]
async fn a_checkout_link_outside_hospitable_is_never_handed_to_the_guest() {
    let world = World::new();
    let (guest, stay) = (world.guest, world.stay());
    let mut body = real_reply();
    body["data"]["booking_url"] = json!("https://pay.example.test/book/quote-1");
    let (address, _) = hospitable_answering(StatusCode::OK, body).await;

    let refused = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::PriceView)
        .await;

    assert!(matches!(refused, Err(Error::ProviderFailed(_))));
}

#[tokio::test]
async fn a_host_cannot_quote_their_own_place() {
    let world = World::new();
    let (host, stay) = (world.host, world.stay());
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;

    let refused = world
        .service(kept_token(), &address)
        .quote(host, stay, Purpose::PriceView)
        .await;

    assert!(matches!(refused, Err(Error::OwnListing)));
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_paused_place_is_refused_and_a_hidden_place_is_not_found_whatever_its_link() {
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;
    let mut paused = World::new();
    paused.listing_row.as_mut().unwrap().open_for_booking = false;
    let (guest, stay) = (paused.guest, paused.stay());
    assert!(matches!(
        paused
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::PriceView)
            .await,
        Err(Error::ListingPaused)
    ));

    let mut paused_unlinked = World::new();
    paused_unlinked
        .listing_row
        .as_mut()
        .unwrap()
        .open_for_booking = false;
    paused_unlinked.links.0.clear();
    let (guest, stay) = (paused_unlinked.guest, paused_unlinked.stay());
    assert!(matches!(
        paused_unlinked
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::PriceView)
            .await,
        Err(Error::ListingPaused)
    ));

    for linked in [true, false] {
        let mut hidden = World::new();
        hidden.listing_row = None;
        if !linked {
            hidden.links.0.clear();
        }
        let (guest, stay) = (hidden.guest, hidden.stay());
        let refused = hidden
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::Reserve)
            .await;
        assert!(
            matches!(refused, Err(Error::ListingNotFound)),
            "linked {linked}: {refused:?}"
        );
    }
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn stays_are_checked_before_hospitable_is_asked() {
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;
    type Change = fn(&mut Stay);
    let cases: [(&str, Change); 7] = [
        ("ends before it starts", |stay| {
            stay.ends_on = stay.starts_on
        }),
        ("too long", |stay| stay.ends_on = date(6, 1)),
        ("no adults", |stay| stay.guests.adults = 0),
        ("negative children", |stay| stay.guests.children = -1),
        ("too many pets", |stay| stay.guests.pets = 51),
        ("in the past", |stay| {
            stay.starts_on = NaiveDate::from_ymd_opt(2026, 12, 31).unwrap()
        }),
        ("more than a year ahead", |stay| {
            stay.starts_on = date(1, 10) + TimeDelta::days(400);
            stay.ends_on = stay.starts_on + TimeDelta::days(2);
        }),
    ];
    for (name, change) in cases {
        let world = World::new();
        let (guest, mut stay) = (world.guest, world.stay());
        change(&mut stay);
        let refused = world
            .service(kept_token(), &address)
            .quote(guest, stay, Purpose::PriceView)
            .await;
        assert!(
            matches!(refused, Err(Error::InvalidStay(_))),
            "{name}: {refused:?}"
        );
    }
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn today_is_judged_in_the_places_own_time_zone() {
    let (address, _) = hospitable_answering(StatusCode::OK, real_reply()).await;
    let mut world = World::new();
    world.now = Utc.with_ymd_and_hms(2027, 1, 10, 5, 0, 0).unwrap();
    let (guest, mut stay) = (world.guest, world.stay());
    stay.starts_on = date(1, 9);

    let quote = world
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::PriceView)
        .await;

    assert!(quote.is_ok(), "{quote:?}");
}

#[tokio::test]
async fn reserving_leaves_guest_details_out_when_there_is_no_email_or_the_lookup_fails() {
    let (address, log) = hospitable_answering(StatusCode::OK, real_reply()).await;
    let mut no_email = World::new();
    no_email.contacts = Some(GuestDetails {
        email: String::new(),
        ..maria()
    });
    let (guest, stay) = (no_email.guest, no_email.stay());
    no_email
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::Reserve)
        .await
        .unwrap();

    let mut lookup_fails = World::new();
    lookup_fails.contacts = None;
    let (guest, stay) = (lookup_fails.guest, lookup_fails.stay());
    lookup_fails
        .service(kept_token(), &address)
        .quote(guest, stay, Purpose::Reserve)
        .await
        .unwrap();

    for seen in log.lock().unwrap().iter() {
        assert_eq!(seen.body.get("guest_details"), None, "{}", seen.body);
        assert_eq!(seen.body["guests"]["adults"], 2);
    }
}

#[tokio::test]
async fn only_places_linked_to_hospitable_offer_direct_checkout() {
    let mut world = World::new();
    let linked = world.listing;
    let elsewhere = Uuid::new_v4();
    world.links.0.insert(
        elsewhere,
        LinkedProperty {
            host_id: world.host,
            provider: ProviderName::LODGIFY,
            property_id: "o-1".to_owned(),
        },
    );
    let service = world.service(kept_token(), "http://127.0.0.1:1");

    assert!(service.offers_direct_checkout(linked).await.unwrap());
    assert!(!service.offers_direct_checkout(elsewhere).await.unwrap());
    assert!(
        !service
            .offers_direct_checkout(Uuid::new_v4())
            .await
            .unwrap()
    );
}

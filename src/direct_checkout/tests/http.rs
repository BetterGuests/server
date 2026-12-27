use axum::body::Body;
use axum::extract::{Path, State};
use axum::routing::post;

use super::super::http::failed;
use super::*;
use crate::web::MaybeUser;

struct QuotesStub {
    outcome: fn() -> Result<CheckoutQuote, Error>,
    asked: Mutex<Vec<(Uuid, Stay, Purpose)>>,
}

#[async_trait]
impl Quotes for QuotesStub {
    async fn quote(
        &self,
        guest_id: Uuid,
        stay: Stay,
        purpose: Purpose,
    ) -> Result<CheckoutQuote, Error> {
        self.asked.lock().unwrap().push((guest_id, stay, purpose));
        (self.outcome)()
    }
}

fn priced() -> Result<CheckoutQuote, Error> {
    Ok(CheckoutQuote {
        quote_id: "quote-1".to_owned(),
        booking_url: BOOKING_URL.to_owned(),
        currency: "USD".to_owned(),
        lines: vec![
            Line {
                kind: LineKind::Stay,
                label: "3 nights".to_owned(),
                amount_cents: 79380,
            },
            Line {
                kind: LineKind::Discount,
                label: "Weekly".to_owned(),
                amount_cents: -4000,
            },
        ],
        nights: vec![NightPrice {
            date: date(1, 10),
            amount_cents: 26460,
        }],
        total_cents: 75380,
        booking_email: None,
    })
}

fn stub(outcome: fn() -> Result<CheckoutQuote, Error>) -> Arc<QuotesStub> {
    Arc::new(QuotesStub {
        outcome,
        asked: Mutex::default(),
    })
}

async fn ask(
    quotes: Arc<QuotesStub>,
    user: Option<Uuid>,
    listing: &str,
    body: &str,
) -> (u16, String) {
    let response = checkout_quote(
        State(quotes as Arc<dyn Quotes>),
        MaybeUser(user),
        Path(listing.to_owned()),
        Body::from(body.to_owned()),
    )
    .await;
    read(response).await
}

async fn read(response: Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

const GOOD_BODY: &str = r#"{"starts_on":"2027-01-10","ends_on":"2027-01-14","adults":2,"children":1,"infants":0,"pets":1}"#;

#[tokio::test]
async fn a_signed_in_guest_gets_the_price_lines_the_app_expects() {
    let quotes = stub(priced);
    let guest = Uuid::new_v4();
    let listing = Uuid::new_v4();

    let (status, body) = ask(quotes.clone(), Some(guest), &listing.to_string(), GOOD_BODY).await;

    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_str::<Value>(&body).unwrap(),
        json!({
            "quote_id": "quote-1",
            "booking_url": BOOKING_URL,
            "currency": "USD",
            "lines": [
                {"kind": "stay", "label": "3 nights", "amount_cents": 79380},
                {"kind": "discount", "label": "Weekly", "amount_cents": -4000}
            ],
            "nights": [{"date": "2027-01-10", "amount_cents": 26460}],
            "total_cents": 75380
        })
    );
    assert_eq!(
        *quotes.asked.lock().unwrap(),
        [(
            guest,
            Stay {
                listing_id: listing,
                starts_on: date(1, 10),
                ends_on: date(1, 14),
                guests: Guests {
                    adults: 2,
                    children: 1,
                    infants: 0,
                    pets: 1,
                },
            },
            Purpose::PriceView
        )]
    );
}

#[tokio::test]
async fn reserve_true_asks_for_a_reservation_and_false_or_null_for_a_price_view() {
    let quotes = stub(priced);
    let user = Some(Uuid::new_v4());
    let listing = Uuid::new_v4().to_string();
    for reserve in ["true", "false", "null"] {
        let body = format!(
            r#"{{"starts_on":"2027-01-10","ends_on":"2027-01-14","adults":2,"reserve":{reserve}}}"#
        );
        assert_eq!(ask(quotes.clone(), user, &listing, &body).await.0, 200);
    }
    let purposes: Vec<Purpose> = quotes
        .asked
        .lock()
        .unwrap()
        .iter()
        .map(|asked| asked.2)
        .collect();
    assert_eq!(
        purposes,
        [Purpose::Reserve, Purpose::PriceView, Purpose::PriceView]
    );
    let not_a_flag =
        r#"{"starts_on":"2027-01-10","ends_on":"2027-01-14","adults":2,"reserve":"yes"}"#;
    assert_eq!(ask(quotes, user, &listing, not_a_flag).await.0, 400);
}

#[tokio::test]
async fn gate_refusals_answer_exactly_like_a_booking_request() {
    type Refusal = fn() -> bookings::Error;
    let cases: [Refusal; 5] = [
        || bookings::Error::StepsRequired(vec!["phone".to_owned(), "agreement".to_owned()]),
        || bookings::Error::StepsRequired(vec!["id_check".to_owned()]),
        || bookings::Error::VerificationRequired,
        || bookings::Error::BookingRefused,
        || bookings::Error::InvalidBooking(String::new()),
    ];
    for refusal in cases {
        let checkout = read(failed(Error::Screening(refusal()))).await;
        let booking = read(bookings::create_failure(refusal())).await;
        assert_eq!(checkout, booking);
    }
    assert_eq!(
        read(failed(Error::Screening(bookings::Error::StepsRequired(vec![
            "phone".to_owned()
        ]))))
        .await,
        (
            403,
            "{\"code\":\"steps_required\",\"error\":\"finish verifying your account before booking: phone\",\"missing\":[\"phone\"]}\n".to_owned()
        )
    );
    assert_eq!(
        read(failed(Error::Screening(bookings::Error::Check(
            "check verification",
            anyhow::anyhow!("database down")
        ))))
        .await,
        (500, "{\"error\":\"could not get the price\"}\n".to_owned())
    );
}

#[tokio::test]
async fn a_signed_out_visitor_is_asked_to_sign_in() {
    let quotes = stub(priced);

    let answered = ask(quotes.clone(), None, &Uuid::new_v4().to_string(), GOOD_BODY).await;

    assert_eq!(
        answered,
        (401, "{\"error\":\"authentication required\"}\n".to_owned())
    );
    assert!(quotes.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn malformed_requests_are_refused_before_any_quote() {
    let quotes = stub(priced);
    let user = Some(Uuid::new_v4());
    let listing = Uuid::new_v4().to_string();
    for (body, message) in [
        ("", "invalid JSON request"),
        ("[]", "invalid JSON request"),
        ("{} {}", "invalid JSON request"),
        (r#"{"adults":2,"coupon":"x"}"#, "invalid JSON request"),
        (r#"{"adults":1.5}"#, "invalid JSON request"),
        (
            r#"{"starts_on":"2027-1-10","ends_on":"2027-01-14","adults":2}"#,
            "starts_on must be a YYYY-MM-DD date",
        ),
        (
            r#"{"starts_on":"2027-01-10","ends_on":"2027-02-30","adults":2}"#,
            "ends_on must be a YYYY-MM-DD date",
        ),
    ] {
        let answered = ask(quotes.clone(), user, &listing, body).await;
        assert_eq!(
            answered,
            (400, format!("{{\"error\":\"{message}\"}}\n")),
            "{body}"
        );
    }
    let not_a_listing = ask(quotes.clone(), user, "not-a-uuid", GOOD_BODY).await;
    assert_eq!(
        not_a_listing,
        (404, "{\"error\":\"listing not found\"}\n".to_owned())
    );
    assert!(quotes.asked.lock().unwrap().is_empty());
}

#[tokio::test]
async fn each_refusal_keeps_its_status_and_never_shows_provider_text() {
    type Refusal = fn() -> Error;
    let cases: [(Refusal, u16, &str, &str); 14] = [
        (
            || Error::InvalidStay("at least one adult must be staying".to_owned()),
            400,
            "at least one adult must be staying",
            "",
        ),
        (|| Error::ListingNotFound, 404, "listing not found", ""),
        (
            || Error::DatesUnavailable,
            409,
            "those dates are no longer available",
            "",
        ),
        (
            || Error::DirectBookingUnavailable(pms::Error::SignInExpired),
            422,
            "this place cannot take direct bookings right now",
            "host_checkout_off",
        ),
        (
            || Error::DirectBookingUnavailable(pms::Error::DirectBookingRefused),
            422,
            "this place cannot take direct bookings right now",
            "host_checkout_off",
        ),
        (
            || Error::OwnListing,
            422,
            "this is your own place, so block the dates instead of booking them",
            "own_place",
        ),
        (
            || Error::ListingPaused,
            422,
            "this listing is not taking bookings right now",
            "listing_paused",
        ),
        (
            || Error::ProviderBusy,
            503,
            "the booking system is busy, try again in a few minutes",
            "",
        ),
        (
            || Error::ProviderFailed(pms::Error::ProviderFailed(": status 500 secret".to_owned())),
            502,
            "we could not get the price, try again",
            "",
        ),
        (
            || Error::Other(pms::Error::Other("database down".into())),
            500,
            "could not get the price",
            "",
        ),
        (
            || Error::Database("look up listing", sqlx::Error::PoolTimedOut),
            500,
            "could not get the price",
            "",
        ),
        (
            || Error::AgainstRule(StayRule::TooShort(Some(4))),
            422,
            "a stay from that day needs at least 4 nights",
            "stay_too_short",
        ),
        (
            || Error::AgainstRule(StayRule::NoArrivals),
            422,
            "guests cannot check in on that day",
            "no_check_in",
        ),
        (
            || Error::AgainstRule(StayRule::Closed),
            422,
            "the host has closed those dates",
            "dates_closed",
        ),
    ];
    for (refusal, status, message, code) in cases {
        let body = if code.is_empty() {
            format!("{{\"error\":\"{message}\"}}\n")
        } else {
            format!("{{\"code\":\"{code}\",\"error\":\"{message}\"}}\n")
        };
        let answered = read(failed(refusal())).await;
        assert_eq!(answered, (status, body), "{message}");
    }
}

#[tokio::test]
async fn the_handler_mounts_as_a_route() {
    let quotes: Arc<dyn Quotes> = stub(priced);
    let _: Router = Router::new()
        .route(
            "/listings/{listing_id}/checkout-quote",
            post(checkout_quote),
        )
        .with_state(quotes);
}

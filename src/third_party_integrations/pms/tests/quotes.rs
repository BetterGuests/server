use std::io::Write;

use chrono::NaiveDate;
use serde_json::{Value, json};

use super::super::hospitable::{hospitable_checkout_link, quote_refusal};
use super::*;

const PROPERTY: &str = "c8c9f4d0-adf7-4562-8672-29f047a02b8b";
const BOOKING_URL: &str = "https://booking.hospitable.com/book/sea-site/123/quote-1";
const REAL_QUOTE_REPLY: &str = include_str!("real_quote_reply.json");
const REAL_GUEST_DETAILS_REFUSAL: &str = r#"{"status_code": 400, "reason_phrase": "The guest details.email must be a valid email address.", "errors": {"guest_details.email": ["The guest details.email must be a valid email address."]}}"#;

fn real_financials() -> Value {
    json!({
        "taxes": [
            {"amount": 11262, "formatted": "$112.62", "label": "State lodging tax", "category": "Taxes"},
            {"amount": 3072, "formatted": "$30.72", "label": "County lodging tax", "category": "Taxes"},
            {"amount": 4096, "formatted": "$40.96", "label": "State sales tax", "category": "Taxes"},
            {"amount": 512, "formatted": "$5.12", "label": "County sales tax", "category": "Taxes"}
        ],
        "fees": [
            {"amount": 23000, "formatted": "$230.00", "label": "Cleaning fee", "category": "Guest fees"},
            {"amount": 0, "formatted": "$0.00", "label": "Service fee", "category": "Guest fees"}
        ],
        "discounts": [],
        "totals": {
            "sub_total": {"amount": 79380, "formatted": "$793.80", "label": "Sub Total", "category": "Subtotal"},
            "total_fees": {"amount": 23000, "formatted": "$230.00", "label": "Total Fees", "category": "Guest total price"},
            "total": {"amount": 121322, "formatted": "$1,213.22", "label": "Total Price", "category": "Guest total price"},
            "total_without_taxes": {"amount": 102380, "formatted": "$1,023.80", "label": "Total without taxes", "category": "Guest total price"}
        }
    })
}

fn reply(financials: Value, booking_url: &str) -> String {
    json!({
        "data": {
            "quote_id": "quote-1",
            "booking_url": booking_url,
            "currency": "USD",
            "financials": financials
        }
    })
    .to_string()
}

fn request(guest: GuestDetails) -> QuoteRequest {
    QuoteRequest {
        property_id: PROPERTY.to_owned(),
        checkin: NaiveDate::from_ymd_opt(2027, 1, 10).unwrap(),
        checkout: NaiveDate::from_ymd_opt(2027, 1, 13).unwrap(),
        guests: Guests {
            adults: 2,
            children: 1,
            infants: 0,
            pets: 0,
        },
        guest,
    }
}

fn maria() -> GuestDetails {
    GuestDetails {
        first_name: "Maria".to_owned(),
        last_name: "Santos".to_owned(),
        email: "maria@example.test".to_owned(),
        phone: "+15551234567".to_owned(),
    }
}

async fn standing_in(status: StatusCode, body: String) -> (HospitableSource, Log) {
    let (address, log) = serve(move |_| (status, body.clone()).into_response()).await;
    let source = HospitableSource::new("client", "secret").with_base_url(address);
    (source, log)
}

async fn quoted(status: StatusCode, body: String, guest: GuestDetails) -> Result<StayQuote, Error> {
    let (source, _) = standing_in(status, body).await;
    source.quote("token", &request(guest), soon()).await
}

fn charge(label: &str, amount_cents: i64) -> Charge {
    Charge {
        label: label.to_owned(),
        amount_cents,
    }
}

#[tokio::test]
async fn the_real_sample_reply_becomes_a_quote_and_the_request_carries_the_stay_and_the_guest() {
    let (source, log) = standing_in(StatusCode::OK, reply(real_financials(), BOOKING_URL)).await;

    let quote = source
        .quote("host-token", &request(maria()), soon())
        .await
        .unwrap();

    assert_eq!(
        quote,
        StayQuote {
            quote_id: "quote-1".to_owned(),
            booking_url: BOOKING_URL.to_owned(),
            currency: "USD".to_owned(),
            stay_cents: 79380,
            fees: vec![charge("Cleaning fee", 23000), charge("Service fee", 0)],
            discounts: vec![],
            taxes: vec![
                charge("State lodging tax", 11262),
                charge("County lodging tax", 3072),
                charge("State sales tax", 4096),
                charge("County sales tax", 512),
            ],
            total_cents: 121322,
        }
    );
    let seen = log.lock().unwrap()[0].clone();
    assert_eq!(seen.method, "POST");
    assert_eq!(seen.path, format!("/v2/properties/{PROPERTY}/quote"));
    assert_eq!(seen.header("authorization"), "Bearer host-token");
    assert_eq!(seen.header("content-type"), "application/json");
    assert_eq!(
        serde_json::from_str::<Value>(&seen.body).unwrap(),
        json!({
            "checkin_date": "2027-01-10",
            "checkout_date": "2027-01-13",
            "guests": {"adults": 2, "children": 1, "infants": 0, "pets": 0},
            "guest_details": {
                "first_name": "Maria",
                "last_name": "Santos",
                "email": "maria@example.test",
                "phone": "+15551234567"
            }
        })
    );
}

#[tokio::test]
async fn the_whole_real_reply_from_2026_12_15_becomes_a_quote() {
    let quote = quoted(StatusCode::OK, REAL_QUOTE_REPLY.to_owned(), maria())
        .await
        .unwrap();

    assert_eq!(quote.quote_id, "97b397da-555f-4522-aa43-9cbd69af4250");
    assert_eq!(
        quote.booking_url,
        "https://booking.hospitable.com/book/b771c3b1/1948762/97b397da-555f-4522-aa43-9cbd69af4250"
    );
    assert_eq!(quote.currency, "USD");
    assert_eq!(quote.stay_cents, 104370);
    assert_eq!(quote.total_cents, 150935);
    assert_eq!(quote.fees.len() + quote.taxes.len(), 6);
    assert!(quote.discounts.is_empty());
}

#[tokio::test]
async fn guest_details_are_left_out_without_an_email_and_missing_parts_are_left_out() {
    let (source, log) = standing_in(StatusCode::OK, reply(real_financials(), BOOKING_URL)).await;
    let no_email = GuestDetails {
        email: " ".to_owned(),
        ..maria()
    };
    let no_phone = GuestDetails {
        phone: String::new(),
        last_name: String::new(),
        ..maria()
    };

    source.quote("t", &request(no_email), soon()).await.unwrap();
    source.quote("t", &request(no_phone), soon()).await.unwrap();

    let bodies: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .map(|seen| serde_json::from_str(&seen.body).unwrap())
        .collect();
    assert_eq!(bodies[0].get("guest_details"), None);
    assert_eq!(
        bodies[1]["guest_details"],
        json!({"first_name": "Maria", "email": "maria@example.test"})
    );
}

#[tokio::test]
async fn totals_sent_as_one_item_lists_parse_like_the_documentation_shows() {
    let mut financials = real_financials();
    for name in ["sub_total", "total_fees", "total", "total_without_taxes"] {
        let entry = financials["totals"][name].take();
        financials["totals"][name] = json!([entry]);
    }

    let quote = quoted(StatusCode::OK, reply(financials, BOOKING_URL), maria())
        .await
        .unwrap();

    assert_eq!((quote.stay_cents, quote.total_cents), (79380, 121322));
}

#[tokio::test]
async fn discounts_always_come_out_negative() {
    let mut financials = real_financials();
    financials["discounts"] = json!([
        {"amount": 4000, "label": "Weekly discount"},
        {"amount": -1500, "label": "Early bird"},
        {"amount": 700, "label": ""}
    ]);

    let quote = quoted(StatusCode::OK, reply(financials, BOOKING_URL), maria())
        .await
        .unwrap();

    assert_eq!(
        quote.discounts,
        vec![
            charge("Weekly discount", -4000),
            charge("Early bird", -1500),
            charge("Discount", -700),
        ]
    );
}

#[tokio::test]
async fn a_checkout_link_away_from_hospitable_is_a_failure() {
    for address in [
        "http://booking.hospitable.com/book/1",
        "https://evil.example/book/1",
        "https://hospitable.com.evil.example/book/1",
        "https://evilhospitable.com/book/1",
        "https://hospitable.com/book/1",
        "https://someone@booking.hospitable.com/book/1",
        "https://booking.hospitable.com:8443/book/1",
        "javascript:alert(1)",
        "",
    ] {
        let refused = quoted(StatusCode::OK, reply(real_financials(), address), maria()).await;
        assert!(
            matches!(refused, Err(Error::ProviderFailed(_))),
            "{address}: {refused:?}"
        );
    }
    for (address, normalized) in [
        (BOOKING_URL, BOOKING_URL),
        (
            "https://direct.hospitable.com/book/1",
            "https://direct.hospitable.com/book/1",
        ),
        (
            "https://BOOKING.Hospitable.com/book/1",
            "https://booking.hospitable.com/book/1",
        ),
        (
            " https://booking.hospitable.com/book/a b",
            "https://booking.hospitable.com/book/a%20b",
        ),
    ] {
        assert_eq!(
            hospitable_checkout_link(address).as_deref(),
            Some(normalized),
            "{address}"
        );
    }
}

#[tokio::test]
async fn the_quote_carries_the_parsed_checkout_link_not_the_raw_text() {
    let quote = quoted(
        StatusCode::OK,
        reply(
            real_financials(),
            "https://BOOKING.Hospitable.com/book/sea-site/123/quote-1",
        ),
        maria(),
    )
    .await
    .unwrap();

    assert_eq!(quote.booking_url, BOOKING_URL);
}

#[tokio::test]
async fn long_labels_and_long_lists_of_charges_are_cut_short() {
    let mut financials = real_financials();
    let long_label = format!("Resort fee {}", "é".repeat(200));
    financials["fees"] = json!([{"amount": 100, "label": long_label}]);
    financials["taxes"] = Value::Array(
        (0..60)
            .map(|number| json!({"amount": 1, "label": format!("Tax {number}")}))
            .collect(),
    );

    let quote = quoted(StatusCode::OK, reply(financials, BOOKING_URL), maria())
        .await
        .unwrap();

    assert_eq!(quote.fees[0].label.chars().count(), 80);
    assert!(quote.fees[0].label.starts_with("Resort fee é"));
    assert_eq!(
        quote.fees.len() + quote.discounts.len() + quote.taxes.len(),
        40
    );
    assert_eq!(quote.taxes.len(), 39);
    assert_eq!(quote.total_cents, 121322);
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn lines_that_do_not_add_up_are_logged_by_amount_and_hospitables_total_is_kept() {
    let mut financials = real_financials();
    financials["totals"]["total"] = json!({"amount": 125000});
    let logs = Logs::default();
    let writer = logs.clone();
    let collecting = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );

    let mismatched = quoted(StatusCode::OK, reply(financials, BOOKING_URL), maria())
        .await
        .unwrap();
    let written_after_mismatch = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    let matching = quoted(
        StatusCode::OK,
        reply(real_financials(), BOOKING_URL),
        maria(),
    )
    .await
    .unwrap();

    drop(collecting);
    let written = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    assert_eq!(mismatched.total_cents, 125000);
    assert_eq!(matching.total_cents, 121322);
    assert!(
        written_after_mismatch.contains("Hospitable quote lines do not add up to its total"),
        "{written_after_mismatch}"
    );
    assert!(
        written_after_mismatch.contains("lines_cents=121322"),
        "{written_after_mismatch}"
    );
    assert!(
        written_after_mismatch.contains("total_cents=125000"),
        "{written_after_mismatch}"
    );
    assert_eq!(written, written_after_mismatch);
    for private in [
        "Maria",
        "maria",
        "Santos",
        "5551234567",
        "quote-1",
        "sea-site",
    ] {
        assert!(!written.contains(private), "{private}: {written}");
    }
}

#[tokio::test]
async fn a_reply_without_an_id_a_currency_or_a_total_is_a_failure() {
    let mut no_total = real_financials();
    no_total["totals"]["total"] = json!({"amount": 0});
    for body in [
        reply(no_total, BOOKING_URL),
        json!({"data": {"booking_url": BOOKING_URL, "currency": "USD", "financials": real_financials()}})
            .to_string(),
        json!({"data": {"quote_id": "q", "booking_url": BOOKING_URL, "financials": real_financials()}})
            .to_string(),
        "not json".to_owned(),
    ] {
        let refused = quoted(StatusCode::OK, body.clone(), maria()).await;
        assert!(
            matches!(refused, Err(Error::ProviderFailed(_))),
            "{body}: {refused:?}"
        );
    }
}

#[tokio::test]
async fn refusals_are_told_apart_by_status() {
    type Expected = fn(&Error) -> bool;
    let cases: [(StatusCode, &str, Expected); 16] = [
        (StatusCode::UNAUTHORIZED, "{}", |error| {
            matches!(error, Error::CredentialsRefused)
        }),
        (
            StatusCode::FORBIDDEN,
            "{\"message\":\"missing scope\"}",
            |error| matches!(error, Error::DirectBookingRefused),
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "{\"message\":\"no direct plan\"}",
            |error| matches!(error, Error::DirectBookingRefused),
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "{\"message\":\"Direct booking is not available for this property\"}",
            |error| matches!(error, Error::DirectBookingRefused),
        ),
        (
            StatusCode::BAD_REQUEST,
            "{\"errors\":{\"checkin_date\":[\"already booked\"]}}",
            |error| matches!(error, Error::DatesUnavailable),
        ),
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "{\"errors\":{\"checkout_date\":[\"must be after the check-in date\"]}}",
            |error| matches!(error, Error::AgainstRule(StayRule::DatesRefused)),
        ),
        (
            StatusCode::BAD_REQUEST,
            "{\"reason_phrase\":\"The minimum stay is 3 nights.\"}",
            |error| matches!(error, Error::AgainstRule(StayRule::TooShort(None))),
        ),
        (
            StatusCode::BAD_REQUEST,
            "{\"errors\":{\"checkout_date\":[\"The maximum stay is 30 nights.\"]}}",
            |error| matches!(error, Error::AgainstRule(StayRule::TooLong)),
        ),
        (
            StatusCode::BAD_REQUEST,
            "{\"errors\":{\"checkin_date\":[\"needs 2 days notice\"]}}",
            |error| matches!(error, Error::AgainstRule(StayRule::ShortNotice)),
        ),
        (
            StatusCode::BAD_REQUEST,
            "{\"errors\":{\"guests.pets\":[\"at least one guest must stay\"]}}",
            |error| matches!(error, Error::AgainstRule(StayRule::PartyRefused)),
        ),
        (
            StatusCode::BAD_REQUEST,
            "{\"message\":\"not available\",\"errors\":{\"guests.adults\":[\"too many guests\"]}}",
            |error| matches!(error, Error::AgainstRule(StayRule::PartyRefused)),
        ),
        (
            StatusCode::BAD_REQUEST,
            REAL_GUEST_DETAILS_REFUSAL,
            |error| matches!(error, Error::ProviderFailed(detail) if detail == ": status 400: guest details"),
        ),
        (StatusCode::CONFLICT, "{}", |error| {
            matches!(error, Error::DatesUnavailable)
        }),
        (StatusCode::TOO_MANY_REQUESTS, "{}", |error| {
            matches!(error, Error::ProviderBusy)
        }),
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "secret detail",
            |error| matches!(error, Error::ProviderFailed(detail) if detail == ": status 500"),
        ),
        (StatusCode::NOT_FOUND, "{}", |error| {
            matches!(error, Error::DirectBookingRefused)
        }),
    ];
    for (status, body, expected) in cases {
        let refusal = quoted(status, body.to_owned(), maria()).await.unwrap_err();
        assert!(expected(&refusal), "{status} {body}: {refusal:?}");
        assert!(expected(&quote_refusal(status, body.as_bytes())));
    }
}

#[tokio::test]
async fn an_unusable_property_id_is_never_sent() {
    let (source, log) = standing_in(StatusCode::OK, reply(real_financials(), BOOKING_URL)).await;
    for property_id in ["", ".", ".."] {
        let refused = source
            .quote(
                "t",
                &QuoteRequest {
                    property_id: property_id.to_owned(),
                    ..request(maria())
                },
                soon(),
            )
            .await;
        assert!(matches!(refused, Err(Error::ProviderFailed(_))));
    }
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn guest_details_never_print() {
    assert_eq!(format!("{:?}", maria()), "GuestDetails([redacted])");
    assert!(!format!("{:?}", request(maria())).contains("maria"));
}

fn sent_guest_details(log: &Log) -> Vec<bool> {
    log.lock()
        .unwrap()
        .iter()
        .map(|seen| {
            serde_json::from_str::<Value>(&seen.body)
                .unwrap()
                .get("guest_details")
                .is_some()
        })
        .collect()
}

#[tokio::test]
async fn the_real_guest_details_refusal_is_retried_once_without_the_details() {
    let (address, log) = serve(|seen| {
        if seen.body.contains("guest_details") {
            (StatusCode::BAD_REQUEST, REAL_GUEST_DETAILS_REFUSAL).into_response()
        } else {
            reply(real_financials(), BOOKING_URL).into_response()
        }
    })
    .await;
    let source = HospitableSource::new("client", "secret").with_base_url(address);

    let quote = source
        .quote("host-token", &request(maria()), soon())
        .await
        .unwrap();

    assert_eq!(quote.total_cents, 121322);
    assert_eq!(sent_guest_details(&log), [true, false]);
}

#[tokio::test]
async fn any_invalid_request_with_guest_details_is_tried_once_more_without_them() {
    for status in [StatusCode::BAD_REQUEST, StatusCode::UNPROCESSABLE_ENTITY] {
        let (source, log) =
            standing_in(status, "{\"message\":\"no direct plan\"}".to_owned()).await;

        let refused = source.quote("t", &request(maria()), soon()).await;

        assert!(
            matches!(refused, Err(Error::DirectBookingRefused)),
            "{status}"
        );
        assert_eq!(sent_guest_details(&log), [true, false], "{status}");
    }
}

#[tokio::test]
async fn a_refusal_without_guest_details_or_of_another_kind_is_not_retried() {
    let (source, log) = standing_in(
        StatusCode::BAD_REQUEST,
        REAL_GUEST_DETAILS_REFUSAL.to_owned(),
    )
    .await;
    let refused = source
        .quote("t", &request(GuestDetails::default()), soon())
        .await;
    assert!(matches!(refused, Err(Error::ProviderFailed(_))));
    assert_eq!(sent_guest_details(&log), [false]);

    for status in [
        StatusCode::FORBIDDEN,
        StatusCode::CONFLICT,
        StatusCode::UNAUTHORIZED,
    ] {
        let (source, log) = standing_in(status, "{}".to_owned()).await;
        source
            .quote("t", &request(maria()), soon())
            .await
            .unwrap_err();
        assert_eq!(sent_guest_details(&log), [true], "{status}");
    }
}

#[tokio::test]
async fn reading_a_booking_is_one_get_that_keeps_empty_fields_and_the_status() {
    let body = json!({"data": [{"platform_id": "HOST-TEST01", "guest": {"email": null}}]});
    let (source, log) = standing_in(StatusCode::OK, body.to_string()).await;
    let arrival = NaiveDate::from_ymd_opt(2027, 1, 10).unwrap();

    let read = source
        .raw_reservations("host-token", PROPERTY, arrival, "HOST-TEST01", soon())
        .await
        .unwrap();

    assert_eq!(read, (200, body));
    let seen = log.lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path, "/v2/reservations");
    assert_eq!(seen[0].header("authorization"), "Bearer host-token");
    let asked: Vec<(String, String)> = url::form_urlencoded::parse(seen[0].query.as_bytes())
        .into_owned()
        .collect();
    for (name, value) in [
        ("properties[]", PROPERTY),
        ("start_date", "2027-01-10"),
        ("end_date", "2027-01-10"),
        ("platform_id", "HOST-TEST01"),
        ("include", "guest,financials"),
    ] {
        assert!(
            asked.contains(&(name.to_owned(), value.to_owned())),
            "{name}"
        );
    }

    let (refusing, _) = standing_in(StatusCode::FORBIDDEN, "no".to_owned()).await;
    let refused = refusing
        .raw_reservations("host-token", PROPERTY, arrival, "HOST-TEST01", soon())
        .await
        .unwrap();
    assert_eq!(refused, (403, Value::Null));
}

#[tokio::test]
async fn hospitables_answer_is_logged_without_the_guest_or_any_key() {
    let logs = Logs::default();
    let writer = logs.clone();
    let collecting = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let key = "k".repeat(64);
    let answer = json!({
        "status_code": 400,
        "reason_phrase": format!("Maria Santos (maria@example.test, +15551234567) cannot stay 2027-01-10. {key}"),
        "errors": {"checkin_date": ["Dates are not available, ask other@example.test or +1 (555) 765-4321"]},
        "input": {"first_name": "Private input"}
    });
    let refused = quoted(StatusCode::BAD_REQUEST, answer.to_string(), maria()).await;
    drop(collecting);

    assert!(matches!(refused, Err(Error::DatesUnavailable)));
    let written = String::from_utf8_lossy(&logs.0.lock().unwrap()).into_owned();
    for shown in [
        "Hospitable refused a quote",
        "status=400",
        "cannot stay 2027-01-10",
        "Dates are not available",
    ] {
        assert!(written.contains(shown), "{shown}: {written}");
    }
    let lower = written.to_lowercase();
    for private in [
        "maria",
        "santos",
        "5551234567",
        "765-4321",
        "@example.test",
        "private input",
        &key,
    ] {
        assert!(!lower.contains(private), "{private}: {written}");
    }
}

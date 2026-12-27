use serde_json::json;

use super::*;

fn booked() -> Value {
    json!({
        "id": "0b7c1c1e-secret-id",
        "platform": "direct",
        "platform_id": "HOST-TEST01",
        "reference_id": "quote-secret",
        "booking_date": "2026-12-27T17:55:00Z",
        "arrival_date": "2027-01-10T00:00:00-05:00",
        "departure_date": "2027-01-13T00:00:00-05:00",
        "reservation_status": {"current": {"category": "accepted"}},
        "guest": {
            "first_name": "Maria",
            "last_name": "Santos",
            "email": "maria@example.test",
            "phone_numbers": ["+15551234567"],
        },
        "financials": {
            "currency": "USD",
            "guest": {
                "fees": [{"label": "Cleaning fee", "amount": 15000}],
                "total_price": {"label": "Guest Total Price", "amount": 62900},
            },
            "host": {"guest_fees": [{"label": "Cleaning Fee", "amount": -15000}]},
        },
    })
}

fn line<'a>(report: &'a [String], name: &str) -> &'a str {
    report
        .iter()
        .find(|line| line.trim_start().starts_with(name))
        .unwrap_or_else(|| panic!("no line for {name}"))
}

#[test]
fn the_fee_leaves_out_the_cleaning_fee() {
    let report = report(&booked());
    assert!(line(&report, "Total the guest paid").ends_with("629.00"));
    assert!(line(&report, "Cleaning fee").ends_with("150.00"));
    assert!(line(&report, "Our 10%").contains("47.90 (10% of 629.00 - 150.00)"));
}

#[test]
fn guest_details_and_ids_are_never_printed() {
    let text = report(&booked()).join("\n");
    for secret in [
        "Maria",
        "Santos",
        "maria@",
        "5551234567",
        "quote-secret",
        "secret-id",
    ] {
        assert!(!text.contains(secret), "{secret} was printed");
    }
    assert!(text.contains("came back (hidden)"));
}

#[test]
fn missing_and_empty_fields_are_told_apart() {
    let mut reservation = booked();
    reservation["guest"]["email"] = Value::Null;
    reservation.as_object_mut().unwrap().remove("reference_id");
    reservation.as_object_mut().unwrap().remove("financials");
    let report = report(&reservation);
    assert!(line(&report, "Guest email").ends_with("sent, but empty"));
    assert!(line(&report, "Our quote id").ends_with("NOT SENT"));
    assert!(line(&report, "Money").contains("financials:read"));
}

#[test]
fn a_cleaning_fee_listed_only_on_the_host_side_is_found() {
    let mut reservation = booked();
    reservation["financials"]["guest"]["fees"] = json!([]);
    assert_eq!(cleaning(&reservation), Some(15000));
    reservation["financials"]["host"]["guest_fees"] = json!([]);
    assert_eq!(cleaning(&reservation), None);
}

#[test]
fn only_the_reservation_with_the_code_is_picked() {
    let reply = json!({"data": [{"platform_id": "HOST-OTHER"}, booked()]});
    assert_eq!(found(&reply, "host-test01"), Some(&booked()));
    assert_eq!(found(&reply, "HOST-NONE"), None);
    assert_eq!(found(&json!({}), "HOST-NONE"), None);
}

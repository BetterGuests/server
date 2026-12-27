use betterguests::fees::host_booking_fee;
use serde_json::Value;

const PLAIN_FIELDS: [(&str, &str); 7] = [
    ("Confirmation code", "/platform_id"),
    ("Booked through", "/platform"),
    ("Booked time", "/booking_date"),
    ("Arrival", "/arrival_date"),
    ("Departure", "/departure_date"),
    ("Status", "/reservation_status/current/category"),
    ("Kind of stay", "/stay_type"),
];
const HIDDEN_FIELDS: [(&str, &str); 6] = [
    ("Reservation id", "/id"),
    ("Our quote id (reference_id)", "/reference_id"),
    ("Guest first name", "/guest/first_name"),
    ("Guest last name", "/guest/last_name"),
    ("Guest email", "/guest/email"),
    ("Guest phone", "/guest/phone_numbers"),
];
const MONEY_LISTS: [(&str, &str); 7] = [
    ("Guest fee", "/financials/guest/fees"),
    ("Guest discount", "/financials/guest/discounts"),
    ("Guest tax", "/financials/guest/taxes"),
    ("Guest adjustment", "/financials/guest/adjustments"),
    ("Host side: guest fee", "/financials/host/guest_fees"),
    ("Host side: host fee", "/financials/host/host_fees"),
    ("Host side: tax", "/financials/host/taxes"),
];
const FIELD_GROUPS: [(&str, &str); 5] = [
    ("reservation", ""),
    ("guest", "/guest"),
    ("financials", "/financials"),
    ("financials.guest", "/financials/guest"),
    ("financials.host", "/financials/host"),
];

pub fn found<'a>(reply: &'a Value, code: &str) -> Option<&'a Value> {
    reply.get("data")?.as_array()?.iter().find(|reservation| {
        ["platform_id", "code"]
            .iter()
            .filter_map(|field| reservation.get(field)?.as_str())
            .any(|there| there.eq_ignore_ascii_case(code))
    })
}

pub fn dollars(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let cents = cents.unsigned_abs();
    format!("{sign}{}.{:02}", cents / 100, cents % 100)
}

fn filled(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => items.iter().any(filled),
        _ => true,
    }
}

fn row(name: &str, outcome: &str) -> String {
    format!("  {name:<30} {outcome}")
}

fn state(value: Option<&Value>, shown: impl FnOnce(&Value) -> String) -> String {
    match value {
        None => "NOT SENT".to_owned(),
        Some(value) if !filled(value) => "sent, but empty".to_owned(),
        Some(value) => shown(value),
    }
}

fn as_text(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| "came back".to_owned(), str::to_owned)
}

fn amount(value: &Value) -> Option<i64> {
    value.get("amount")?.as_i64()
}

fn lines<'a>(reservation: &'a Value, path: &str) -> Vec<(&'a str, i64)> {
    reservation
        .pointer(path)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|line| Some((line.get("label")?.as_str()?, amount(line)?)))
        .collect()
}

fn cleaning(reservation: &Value) -> Option<i64> {
    ["/financials/guest/fees", "/financials/host/guest_fees"]
        .iter()
        .find_map(|path| {
            let cleaning: Vec<i64> = lines(reservation, path)
                .into_iter()
                .filter(|(label, _)| label.to_lowercase().contains("clean"))
                .map(|(_, cents)| cents.abs())
                .collect();
            (!cleaning.is_empty()).then(|| cleaning.iter().sum())
        })
}

fn money(reservation: &Value) -> Vec<String> {
    if reservation.get("financials").is_none_or(Value::is_null) {
        return vec![row(
            "Money",
            "NOT SENT: the app most likely lacks financials:read",
        )];
    }
    let total = reservation
        .pointer("/financials/guest/total_price")
        .and_then(amount);
    let cleaning = cleaning(reservation);
    let known = |cents: Option<i64>| cents.map_or_else(|| "NOT SENT".to_owned(), dollars);
    let mut report = vec![
        row(
            "Currency",
            &state(reservation.pointer("/financials/currency"), as_text),
        ),
        row("Total the guest paid", &known(total)),
        row("Cleaning fee", &known(cleaning)),
    ];
    for (name, path) in MONEY_LISTS {
        for (label, cents) in lines(reservation, path) {
            report.push(row(name, &format!("{label}: {}", dollars(cents))));
        }
    }
    report.push(row(
        "Our 10% without cleaning",
        &match (total, cleaning) {
            (Some(total), Some(cleaning)) => format!(
                "{} (10% of {} - {})",
                dollars(host_booking_fee(total - cleaning)),
                dollars(total),
                dollars(cleaning)
            ),
            _ => "cannot be worked out from this reply".to_owned(),
        },
    ));
    report
}

pub fn report(reservation: &Value) -> Vec<String> {
    let mut report = Vec::new();
    for (name, path) in PLAIN_FIELDS {
        report.push(row(name, &state(reservation.pointer(path), as_text)));
    }
    for (name, path) in HIDDEN_FIELDS {
        let outcome = state(reservation.pointer(path), |_| {
            "came back (hidden)".to_owned()
        });
        report.push(row(name, &outcome));
    }
    report.extend(money(reservation));
    report.push("Names of every field that came back:".to_owned());
    for (name, path) in FIELD_GROUPS {
        if let Some(fields) = reservation.pointer(path).and_then(Value::as_object) {
            let names: Vec<&str> = fields.keys().map(String::as_str).collect();
            report.push(format!("  {name}: {}", names.join(", ")));
        }
    }
    report
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

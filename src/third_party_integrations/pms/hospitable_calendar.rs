use std::sync::LazyLock;

use chrono::{Days as DayCount, NaiveDate, Utc};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use super::client::{FlexibleNumber, Payload, detail_address, failed};
use super::{Error, GuestDetails, HospitableBookings, StayRule};
use crate::listings::is_nightly_price;

const MAX_ANSWER_CHARS: usize = 500;
const PRICED_AHEAD: DayCount = DayCount::new(90);
const HIDDEN: &str = "[hidden]";
const ANSWER_FIELDS: [&str; 4] = ["reason_phrase", "message", "error", "errors"];

static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?x)
        [^\s@'\x22<>]+@[^\s@'\x22<>]+
        | \+\d[\d\s().-]{6,}\d
        | \(?\b\d{3}\)?[\s.-]\d{3}[\s.-]\d{4}\b
        | \b\d{10,}\b
        | [A-Za-z0-9._~+/=-]{40,}",
    )
    .expect("the pattern for private details is valid")
});

pub(super) fn answer_for_logs(body: &[u8], guest: &GuestDetails) -> String {
    let said = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(mut fields)) => {
            fields.retain(|name, _| ANSWER_FIELDS.contains(&name.as_str()));
            Value::Object(fields).to_string()
        }
        Ok(_) => String::new(),
        Err(_) => String::from_utf8_lossy(body).into_owned(),
    };
    let known = [
        &guest.email,
        &guest.phone,
        &guest.first_name,
        &guest.last_name,
    ];
    let mut shown = said;
    for detail in known.into_iter().map(|detail| detail.trim()) {
        if detail.is_empty() {
            continue;
        }
        if let Ok(detail) = Regex::new(&format!("(?i){}", regex::escape(detail))) {
            shown = detail.replace_all(&shown, HIDDEN).into_owned();
        }
    }
    PRIVATE
        .replace_all(&shown, HIDDEN)
        .chars()
        .map(|letter| if letter.is_control() { ' ' } else { letter })
        .take(MAX_ANSWER_CHARS)
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NightState {
    Open,
    Booked,
    ShortNotice,
    NotOpenYet,
    Closed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalendarDay {
    pub date: NaiveDate,
    pub night: NightState,
    pub minimum_nights: i64,
    pub arrivals: bool,
    pub departures: bool,
    pub price_cents: Option<i64>,
    pub currency: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DayStatus {
    #[serde(deserialize_with = "crate::web::null_as_default")]
    reason: String,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    source_type: String,
    available: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DayPrice {
    amount: Option<FlexibleNumber>,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    currency: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct DayReply {
    date: String,
    min_stay: Option<FlexibleNumber>,
    status: DayStatus,
    price: Value,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    closed_for_checkin: bool,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    closed_for_checkout: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Days {
    days: Vec<DayReply>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct CalendarReply {
    data: Days,
}

impl Payload for CalendarReply {}

impl DayStatus {
    fn night(&self) -> NightState {
        if self.available.unwrap_or(true) {
            return NightState::Open;
        }
        match (self.reason.as_str(), self.source_type.as_str()) {
            ("RESERVED", _) | (_, "RESERVATION") => NightState::Booked,
            (_, "ADVANCED_NOTICE") => NightState::ShortNotice,
            (_, "AVAILABILITY_WINDOW") => NightState::NotOpenYet,
            _ => NightState::Closed,
        }
    }
}

impl DayReply {
    fn day(self) -> Option<CalendarDay> {
        let date = self.date.get(..10)?.parse().ok()?;
        let price: DayPrice = serde_json::from_value(self.price).unwrap_or_default();
        Some(CalendarDay {
            date,
            night: self.status.night(),
            minimum_nights: self
                .min_stay
                .map_or(1, |nights| nights.0.round() as i64)
                .max(1),
            arrivals: !self.closed_for_checkin,
            departures: !self.closed_for_checkout,
            price_cents: price
                .amount
                .map(|amount| amount.0.round() as i64)
                .filter(|cents| *cents > 0),
            currency: price.currency.trim().to_ascii_uppercase(),
        })
    }
}

impl CalendarReply {
    pub(super) fn usual_night(self) -> Option<(i64, String)> {
        let mut nights: Vec<(i64, String)> = self
            .data
            .days
            .into_iter()
            .filter_map(DayReply::day)
            .filter(|day| day.night == NightState::Open)
            .filter_map(|day| Some((day.price_cents?, day.currency)))
            .filter(|(cents, _)| is_nightly_price(*cents))
            .collect();
        let currency = nights.first()?.1.clone();
        nights.retain(|(_, other)| *other == currency);
        nights.sort_unstable();
        let middle = (nights.len() - 1) / 2;
        Some(nights.swap_remove(middle))
    }
}

pub(super) fn calendar_ahead(base: &str, property_id: &str) -> Option<String> {
    let first = Utc::now().date_naive();
    let last = first + PRICED_AHEAD;
    calendar_address(base, property_id, first, last)
}

fn calendar_address(
    base: &str,
    property_id: &str,
    first: NaiveDate,
    last: NaiveDate,
) -> Option<String> {
    detail_address(
        base,
        "/v2/properties/",
        property_id,
        &format!("/calendar?start_date={first}&end_date={last}"),
    )
}

impl HospitableBookings {
    pub async fn calendar(
        &self,
        host_id: Uuid,
        property_id: &str,
        first: NaiveDate,
        last: NaiveDate,
    ) -> Result<Vec<CalendarDay>, Error> {
        let address = calendar_address(self.address(), property_id, first, last)
            .ok_or_else(|| failed("unusable property id"))?;
        let reply: CalendarReply = self
            .read(host_id, &address)
            .await?
            .ok_or_else(|| failed("status 404"))?;
        let mut days: Vec<CalendarDay> = reply
            .data
            .days
            .into_iter()
            .filter_map(DayReply::day)
            .collect();
        if days.is_empty() {
            return Err(failed("a calendar without days"));
        }
        days.sort_by_key(|day| day.date);
        days.dedup_by_key(|day| day.date);
        Ok(days)
    }
}

fn on(days: &[CalendarDay], date: NaiveDate) -> Option<&CalendarDay> {
    days.binary_search_by_key(&date, |day| day.date)
        .ok()
        .and_then(|index| days.get(index))
}

pub fn check_stay(
    days: &[CalendarDay],
    arrival: NaiveDate,
    departure: NaiveDate,
) -> Result<(), Error> {
    let closed = days
        .iter()
        .filter(|day| day.date >= arrival && day.date < departure)
        .map(|day| day.night)
        .find(|night| *night != NightState::Open);
    match closed {
        None | Some(NightState::Open) => {}
        Some(NightState::Booked) => return Err(Error::DatesUnavailable),
        Some(NightState::ShortNotice) => return Err(Error::AgainstRule(StayRule::ShortNotice)),
        Some(NightState::NotOpenYet) => return Err(Error::AgainstRule(StayRule::NotOpenYet)),
        Some(NightState::Closed) => return Err(Error::AgainstRule(StayRule::Closed)),
    }
    if let Some(day) = on(days, arrival) {
        if !day.arrivals {
            return Err(Error::AgainstRule(StayRule::NoArrivals));
        }
        if (departure - arrival).num_days() < day.minimum_nights {
            return Err(Error::AgainstRule(StayRule::TooShort(Some(
                day.minimum_nights,
            ))));
        }
    }
    if on(days, departure).is_some_and(|day| !day.departures) {
        return Err(Error::AgainstRule(StayRule::NoDepartures));
    }
    Ok(())
}

pub fn nightly_prices(
    days: &[CalendarDay],
    arrival: NaiveDate,
    departure: NaiveDate,
    currency: &str,
) -> Option<Vec<(NaiveDate, i64)>> {
    arrival
        .iter_days()
        .take_while(|date| *date < departure)
        .map(|date| {
            on(days, date)
                .filter(|day| day.currency == currency)
                .and_then(|day| day.price_cents)
                .map(|cents| (date, cents))
        })
        .collect()
}

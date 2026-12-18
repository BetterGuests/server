use std::collections::BTreeMap;

use chrono::{Days, NaiveDate};
use serde::Deserialize;
use serde_json::Value;

use super::{RATE_PLAN_ID, ROOM_TYPE_ID};

const PLATFORM_CURRENCY: &str = "USD";
const PRICE_CENTS: std::ops::RangeInclusive<i64> = 100..=10_000_000;
const LONGEST_MINIMUM: i64 = 90;
const LONGEST_MAXIMUM: i64 = 1000;
pub(super) const HORIZON_DAYS: u64 = 731;

pub(super) const WRONG_CURRENCY: &str =
    "Your property system sent a price that is not in US dollars. Switch this rate to USD there.";
pub(super) const WRONG_PRICE: &str =
    "Your property system sent a price we can't use. Nightly prices must be from $1 to $100,000.";
pub(super) const WRONG_ROOM: &str = "Your property system sent changes for a room or rate we don't have. Match this listing again there.";
pub(super) const WRONG_SHAPE: &str = "Your property system sent a change we could not read.";

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Payload {
    pub data: Vec<Notification>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Notification {
    pub attributes: NotificationAttributes,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct NotificationAttributes {
    pub request_id: Option<String>,
    pub hotel_code: String,
    pub changes: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct Change {
    #[serde(rename = "type")]
    kind: String,
    attributes: ChangeAttributes,
}

#[derive(Debug, Deserialize)]
struct ChangeAttributes {
    room_type_id: Option<String>,
    rate_plan_id: Option<String>,
    date_from: NaiveDate,
    date_to: NaiveDate,
    availability: Option<i64>,
    // Read on its own, so a price we can't read never hides a closed date sent with it.
    rates: Option<Value>,
    stop_sell: Option<bool>,
    closed_to_arrival: Option<bool>,
    closed_to_departure: Option<bool>,
    min_stay_arrival: Option<i64>,
    min_stay: Option<i64>,
    min_stay_through: Option<i64>,
    max_stay: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct Rate {
    rate: Value,
    currency: Option<String>,
    occupancy: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NightChange {
    pub sold_out: Option<bool>,
    pub stop_sell: Option<bool>,
    pub closed_to_arrival: Option<bool>,
    pub closed_to_departure: Option<bool>,
    pub max_stay: Option<i32>,
    pub minimum_nights: Option<i32>,
    pub price_cents: Option<i32>,
}

impl NightChange {
    fn then(&mut self, later: &Self) {
        fn newer<T: Copy>(current: &mut Option<T>, later: Option<T>) {
            *current = later.or(*current);
        }
        newer(&mut self.sold_out, later.sold_out);
        newer(&mut self.stop_sell, later.stop_sell);
        newer(&mut self.closed_to_arrival, later.closed_to_arrival);
        newer(&mut self.closed_to_departure, later.closed_to_departure);
        newer(&mut self.max_stay, later.max_stay);
        newer(&mut self.minimum_nights, later.minimum_nights);
        newer(&mut self.price_cents, later.price_cents);
    }
}

// A problem never holds back the usable changes: dropping a closed date because the price next to
// it was wrong would let a guest request a night that is already taken.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    pub nights: BTreeMap<NaiveDate, NightChange>,
    pub problem: Option<&'static str>,
}

fn cents(raw: &Value) -> Option<i64> {
    let text = match raw {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let digits = |part: &str| part.bytes().all(|byte| byte.is_ascii_digit());
    if whole.is_empty() || whole.len() > 9 || !digits(whole) || !digits(fraction) {
        return None;
    }
    let (pennies, smaller) = fraction.split_at(fraction.len().min(2));
    if smaller.bytes().any(|byte| byte != b'0') {
        return None;
    }
    let pennies = format!("{pennies:0<2}");
    Some(whole.parse::<i64>().ok()? * 100 + pennies.parse::<i64>().ok()?)
}

fn price_of(sent: Option<&Value>, max_guests: i32) -> Result<Option<i32>, &'static str> {
    let Some(sent) = sent else {
        return Ok(None);
    };
    let rates = Vec::<Rate>::deserialize(sent).map_err(|_| WRONG_PRICE)?;
    let Some(rate) = rates
        .iter()
        .find(|rate| rate.occupancy == Some(max_guests.into()))
        .or_else(|| rates.iter().max_by_key(|rate| rate.occupancy))
    else {
        return Ok(None);
    };
    let dollars = rate
        .currency
        .as_deref()
        .is_some_and(|currency| currency.eq_ignore_ascii_case(PLATFORM_CURRENCY));
    if !dollars {
        return Err(WRONG_CURRENCY);
    }
    cents(&rate.rate)
        .filter(|cents| PRICE_CENTS.contains(cents))
        .and_then(|cents| i32::try_from(cents).ok())
        .map(Some)
        .ok_or(WRONG_PRICE)
}

fn within(value: i64, least: i64, most: i64) -> i32 {
    i32::try_from(value.clamp(least, most)).unwrap_or(i32::MAX)
}

fn is_ours(attributes: &ChangeAttributes) -> bool {
    let matches = |id: &Option<String>, ours: &str| id.as_deref().is_none_or(|id| id == ours);
    matches(&attributes.room_type_id, ROOM_TYPE_ID)
        && matches(&attributes.rate_plan_id, RATE_PLAN_ID)
}

// date_to is read as the last night changed, the way Channex's own examples use it.
pub fn read_changes(raw: &[Value], max_guests: i32, today: NaiveDate) -> Changes {
    let mut read = Changes::default();
    let earliest = today - Days::new(1);
    let latest = today + Days::new(HORIZON_DAYS);
    for entry in raw {
        let Ok(Change { kind, attributes }) = Change::deserialize(entry) else {
            read.problem = Some(WRONG_SHAPE);
            continue;
        };
        if !is_ours(&attributes) {
            read.problem = Some(WRONG_ROOM);
            continue;
        }
        let backwards = attributes.date_to < attributes.date_from;
        let no_value = kind == "availability_changes" && attributes.availability.is_none();
        if backwards || no_value {
            read.problem = Some(WRONG_SHAPE);
            continue;
        }
        let change = match kind.as_str() {
            "availability_changes" => NightChange {
                sold_out: attributes.availability.map(|rooms| rooms < 1),
                ..NightChange::default()
            },
            "restriction_changes" => {
                let price =
                    price_of(attributes.rates.as_ref(), max_guests).unwrap_or_else(|problem| {
                        read.problem = Some(problem);
                        None
                    });
                NightChange {
                    sold_out: None,
                    stop_sell: attributes.stop_sell,
                    closed_to_arrival: attributes.closed_to_arrival,
                    closed_to_departure: attributes.closed_to_departure,
                    max_stay: attributes
                        .max_stay
                        .map(|most| within(most, 0, LONGEST_MAXIMUM)),
                    minimum_nights: attributes
                        .min_stay_arrival
                        .or(attributes.min_stay)
                        .or(attributes.min_stay_through)
                        .map(|least| within(least, 1, LONGEST_MINIMUM)),
                    price_cents: price,
                }
            }
            _ => {
                read.problem = Some(WRONG_SHAPE);
                continue;
            }
        };
        if change == NightChange::default() {
            continue;
        }
        let first = attributes.date_from.max(earliest);
        let last = attributes.date_to.min(latest);
        for night in first.iter_days().take_while(|night| *night <= last) {
            read.nights.entry(night).or_default().then(&change);
        }
    }
    read
}

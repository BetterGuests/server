use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::instructions::SEARCH_INSTRUCTIONS;
use crate::listings::{self, Amenity};
use crate::screening::{MessageRequest, MessagesClient};
use crate::web;

const MAX_SEARCH_TOKENS: u32 = 4000;
const SEARCH_RETRIES: u32 = 1;
const SEARCH_DEADLINE: Duration = Duration::from_secs(15);
const TOGGLE_VARIABLE: &str = "SMART_SEARCH_ENABLED";
const MAX_QUERY_CHARS: usize = 300;
const MAX_PLACE_CHARS: usize = 80;
const MAX_UNMATCHED: usize = 5;
const MAX_GUESTS: i64 = 50;
const MAX_PARTY_EXTRAS: i64 = 10;
const MAX_NIGHTLY_USD: i64 = 100_000;
const MAX_STAY_NIGHTS: u64 = 365;
const MAX_DAYS_AHEAD: u64 = 730;
const MAX_CLOCK_SKEW_DAYS: i64 = 2;
const PETS_AMENITY: &str = "pets_allowed";

const STAY_TYPES: [&str; 4] = ["any", "room", "house", "unique"];
const FLEXIBLE_LENGTHS: [&str; 4] = ["", "weekend", "week", "month"];
const PROPERTY_TYPES: [&str; 8] = [
    "",
    "house",
    "apartment",
    "condo",
    "townhouse",
    "villa",
    "cabin",
    "cottage",
];

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid search query")]
    InvalidQuery,
    #[error("search query was not understood{0}")]
    NotUnderstood(String),
    #[error("search assistant failed: {0}")]
    AssistantFails(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub api_key: String,
    pub workspace_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub text: String,
    pub today: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Interpretation {
    #[serde(deserialize_with = "web::null_as_default")]
    pub place: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub check_in: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub check_out: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub flexible_length: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub flexible_months: Vec<i64>,
    #[serde(deserialize_with = "web::null_as_default")]
    pub adults: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub children: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub infants: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub pets: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub min_nightly_usd: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub max_nightly_usd: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub stay_type: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub property_type: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub amenities: Vec<String>,
    #[serde(deserialize_with = "web::null_as_default")]
    pub unmatched: Vec<String>,
}

#[async_trait]
pub trait Interpreter: Send + Sync {
    async fn interpret(&self, query: Query) -> Result<Interpretation, Error>;
}

pub fn config_from_lookup(lookup: impl Fn(&str) -> String) -> Option<Config> {
    let config = Config {
        api_key: lookup("ANTHROPIC_API_KEY").trim().to_owned(),
        workspace_id: lookup("ANTHROPIC_WORKSPACE_ID").trim().to_owned(),
    };
    let switched_on = lookup(TOGGLE_VARIABLE).trim() == "true";
    (switched_on && !config.api_key.is_empty()).then_some(config)
}

pub struct SearchAssistService {
    client: MessagesClient,
    pub(super) now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl SearchAssistService {
    pub fn new(config: &Config) -> Self {
        Self::with_client(MessagesClient::new(
            &config.api_key,
            &config.workspace_id,
            SEARCH_RETRIES,
        ))
    }

    pub fn with_client(client: MessagesClient) -> Self {
        Self {
            client,
            now: Box::new(Utc::now),
        }
    }

    pub(super) fn guest_date(&self, claimed: &str) -> NaiveDate {
        let server_today = (self.now)().date_naive();
        listings::parse_date(claimed)
            .filter(|date| (*date - server_today).num_days().abs() <= MAX_CLOCK_SKEW_DAYS)
            .unwrap_or(server_today)
    }
}

#[async_trait]
impl Interpreter for SearchAssistService {
    async fn interpret(&self, query: Query) -> Result<Interpretation, Error> {
        let text = query.text.trim();
        if text.is_empty() || text.chars().count() > MAX_QUERY_CHARS {
            return Err(Error::InvalidQuery);
        }
        let today = self.guest_date(&query.today);
        let request = search_request(text, today);
        let message = tokio::time::timeout(SEARCH_DEADLINE, self.client.create(&request))
            .await
            .map_err(|_| Error::AssistantFails("deadline exceeded".to_owned()))?
            .map_err(|error| Error::AssistantFails(error.to_string()))?;
        if message.stop_reason != "end_turn" {
            return Err(Error::NotUnderstood(format!(
                ": stopped early ({})",
                message.stop_reason
            )));
        }
        let answer = message
            .first_text()
            .ok_or_else(|| Error::NotUnderstood(String::new()))?;
        interpretation_from(answer, today)
    }
}

#[derive(Serialize)]
struct SearchInput<'a> {
    today: String,
    weekday: String,
    guest_request: &'a str,
}

fn escaped_like_go(json: &str) -> String {
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

fn search_request(text: &str, today: NaiveDate) -> MessageRequest {
    let input = SearchInput {
        today: today.to_string(),
        weekday: today.format("%A").to_string(),
        guest_request: text,
    };
    let encoded = serde_json::to_string(&input).unwrap_or_default();
    MessageRequest::structured(
        MAX_SEARCH_TOKENS,
        SEARCH_INSTRUCTIONS,
        json!([{ "text": escaped_like_go(&encoded), "type": "text" }]),
        interpretation_schema(),
    )
}

pub(super) fn searchable_amenities() -> Vec<&'static str> {
    Amenity::CURRENT
        .iter()
        .map(Amenity::as_str)
        .chain([PETS_AMENITY])
        .collect()
}

pub(super) fn interpretation_schema() -> Value {
    let text = json!({ "type": "string" });
    let number = json!({ "type": "integer" });
    let list_of = |items: &Value| json!({ "type": "array", "items": items });
    let one_of = |values: &[&str]| json!({ "type": "string", "enum": values });
    let properties = json!({
        "place": text,
        "check_in": text,
        "check_out": text,
        "flexible_length": one_of(&FLEXIBLE_LENGTHS),
        "flexible_months": list_of(&number),
        "adults": number,
        "children": number,
        "infants": number,
        "pets": number,
        "min_nightly_usd": number,
        "max_nightly_usd": number,
        "stay_type": one_of(&STAY_TYPES),
        "property_type": one_of(&PROPERTY_TYPES),
        "amenities": list_of(&one_of(&searchable_amenities())),
        "unmatched": list_of(&text),
    });
    let mut required: Vec<&String> = properties
        .as_object()
        .map(|object| object.keys().collect())
        .unwrap_or_default();
    required.sort_unstable();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn interpretation_from(text: &str, today: NaiveDate) -> Result<Interpretation, Error> {
    let mut answer: Interpretation = web::decode(text.trim().as_bytes())
        .ok_or_else(|| Error::NotUnderstood(": decode: invalid JSON".to_owned()))?;
    answer.place = shortened(&answer.place, MAX_PLACE_CHARS);
    let (check_in, check_out) = bookable_dates(&answer.check_in, &answer.check_out, today);
    (answer.check_in, answer.check_out) = (check_in, check_out);
    let has_dates = !answer.check_in.is_empty();
    if !FLEXIBLE_LENGTHS.contains(&answer.flexible_length.as_str()) || has_dates {
        answer.flexible_length.clear();
    }
    answer.flexible_months = calendar_months(&answer.flexible_months, has_dates);
    answer.adults = answer.adults.clamp(0, MAX_GUESTS);
    answer.children = answer.children.clamp(0, MAX_GUESTS);
    answer.infants = answer.infants.clamp(0, MAX_PARTY_EXTRAS);
    answer.pets = answer.pets.clamp(0, MAX_PARTY_EXTRAS);
    answer.min_nightly_usd = answer.min_nightly_usd.clamp(0, MAX_NIGHTLY_USD);
    answer.max_nightly_usd = answer.max_nightly_usd.clamp(0, MAX_NIGHTLY_USD);
    if answer.max_nightly_usd > 0 && answer.min_nightly_usd > answer.max_nightly_usd {
        answer.min_nightly_usd = 0;
    }
    if !STAY_TYPES.contains(&answer.stay_type.as_str()) {
        answer.stay_type = "any".to_owned();
    }
    if !PROPERTY_TYPES.contains(&answer.property_type.as_str()) {
        answer.property_type.clear();
    }
    answer.amenities = known_amenities(answer.amenities);
    answer.unmatched = short_wishes(&answer.unmatched);
    if found_nothing(&answer) {
        return Err(Error::NotUnderstood(String::new()));
    }
    Ok(answer)
}

fn found_nothing(answer: &Interpretation) -> bool {
    answer.place.is_empty()
        && answer.check_in.is_empty()
        && answer.flexible_length.is_empty()
        && answer.flexible_months.is_empty()
        && answer.adults + answer.children + answer.infants + answer.pets == 0
        && answer.min_nightly_usd == 0
        && answer.max_nightly_usd == 0
        && answer.stay_type == "any"
        && answer.property_type.is_empty()
        && answer.amenities.is_empty()
}

pub(super) fn bookable_dates(
    check_in: &str,
    check_out: &str,
    today: NaiveDate,
) -> (String, String) {
    let latest = today.checked_add_days(Days::new(MAX_DAYS_AHEAD));
    let Some(start) = listings::parse_date(check_in)
        .filter(|start| *start >= today && latest.is_some_and(|latest| *start <= latest))
    else {
        return (String::new(), String::new());
    };
    let longest = start.checked_add_days(Days::new(MAX_STAY_NIGHTS));
    let ends = listings::parse_date(check_out)
        .is_some_and(|end| end > start && longest.is_some_and(|longest| end <= longest));
    let check_out = if ends { check_out } else { "" };
    (check_in.to_owned(), check_out.to_owned())
}

fn calendar_months(months: &[i64], has_dates: bool) -> Vec<i64> {
    let mut kept = Vec::new();
    for month in months {
        if !has_dates && (1..=12).contains(month) && !kept.contains(month) {
            kept.push(*month);
        }
    }
    kept
}

fn known_amenities(amenities: Vec<String>) -> Vec<String> {
    let known = searchable_amenities();
    let mut kept: Vec<String> = Vec::new();
    for amenity in amenities {
        if known.contains(&amenity.as_str()) && !kept.contains(&amenity) {
            kept.push(amenity);
        }
    }
    kept
}

fn short_wishes(wishes: &[String]) -> Vec<String> {
    wishes
        .iter()
        .map(|wish| shortened(wish, MAX_PLACE_CHARS))
        .filter(|wish| !wish.is_empty())
        .take(MAX_UNMATCHED)
        .collect()
}

fn shortened(text: &str, limit: usize) -> String {
    let cut: String = text.trim().chars().take(limit).collect();
    cut.trim().to_owned()
}

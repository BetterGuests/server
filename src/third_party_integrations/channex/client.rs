use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use reqwest::{Method, RequestBuilder, StatusCode};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::{
    CURRENCY, ChannelManager, ChannelProperty, Error, Feed, ListingFacts, Night, Revision,
    RevisionStatus, Unreadable,
};
use crate::web::null_as_default;

pub const STAGING_ADDRESS: &str = "https://staging.channex.io";
const REQUEST_DEADLINE: Duration = Duration::from_secs(20);
const MAX_RESPONSE_BYTES: usize = 4 << 20;
const FEED_PAGE: usize = 100;
const MAX_FEED_PAGES: usize = 50;
const MAX_TITLE_CHARS: usize = 255;
const RATE_PLAN_TITLE: &str = "Better Guests nightly rate";
const VACATION_RENTAL_TYPE: &str = "apartment";

pub struct ChannexClient {
    http: reqwest::Client,
    address: String,
    api_key: String,
}

impl std::fmt::Debug for ChannexClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChannexClient")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Created {
    data: Resource,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Resource {
    id: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Occupancy {
    #[serde(deserialize_with = "null_as_default")]
    adults: i32,
    #[serde(deserialize_with = "null_as_default")]
    children: i32,
    #[serde(deserialize_with = "null_as_default")]
    infants: i32,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RevisionAttributes {
    #[serde(deserialize_with = "null_as_default")]
    id: String,
    #[serde(deserialize_with = "null_as_default")]
    booking_id: String,
    #[serde(deserialize_with = "null_as_default")]
    property_id: String,
    #[serde(deserialize_with = "null_as_default")]
    status: String,
    #[serde(deserialize_with = "null_as_default")]
    ota_name: String,
    #[serde(deserialize_with = "null_as_default")]
    ota_reservation_code: String,
    #[serde(deserialize_with = "null_as_default")]
    arrival_date: String,
    #[serde(deserialize_with = "null_as_default")]
    departure_date: String,
    amount: Value,
    #[serde(deserialize_with = "null_as_default")]
    currency: String,
    #[serde(deserialize_with = "null_as_default")]
    occupancy: Occupancy,
    #[serde(deserialize_with = "null_as_default")]
    inserted_at: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RevisionResource {
    attributes: RevisionAttributes,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OneRevision {
    data: RevisionResource,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RevisionFeed {
    data: Vec<Value>,
    meta: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Accepted {
    meta: AcceptedMeta,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct AcceptedMeta {
    warnings: Vec<Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Problem {
    errors: Value,
}

pub fn decimal_cents(amount: &Value) -> Option<i64> {
    let text = match amount {
        Value::String(text) => text.trim().to_owned(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    if whole.is_empty()
        || !whole.bytes().all(|byte| byte.is_ascii_digit())
        || fraction.len() > 2
        || !fraction.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    let cents: i64 = format!("{fraction:0<2}").parse().ok()?;
    whole
        .parse::<i64>()
        .ok()?
        .checked_mul(100)?
        .checked_add(cents)
}

fn cents_as_decimal(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, cents % 100)
}

fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 200
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn moment(text: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(text)
        .map(|at| at.to_utc())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f").map(|at| at.and_utc())
        })
        .ok()
}

fn revision_from(attributes: RevisionAttributes) -> Option<Revision> {
    let status = match attributes.status.as_str() {
        "new" => RevisionStatus::New,
        "modified" => RevisionStatus::Modified,
        "cancelled" => RevisionStatus::Cancelled,
        _ => return None,
    };
    let arrival = NaiveDate::parse_from_str(&attributes.arrival_date, "%Y-%m-%d").ok()?;
    let departure = NaiveDate::parse_from_str(&attributes.departure_date, "%Y-%m-%d").ok()?;
    let currency = Some(attributes.currency.trim().to_ascii_uppercase())
        .filter(|code| code.len() == 3 && code.bytes().all(|byte| byte.is_ascii_alphabetic()));
    if !safe_id(&attributes.id)
        || !safe_id(&attributes.booking_id)
        || !safe_id(&attributes.property_id)
        || departure <= arrival
    {
        return None;
    }
    Some(Revision {
        id: attributes.id,
        booking_id: attributes.booking_id,
        property_id: attributes.property_id,
        status,
        channel: attributes.ota_name,
        reservation_code: attributes.ota_reservation_code,
        arrival,
        departure,
        amount_cents: decimal_cents(&attributes.amount),
        currency,
        adults: attributes.occupancy.adults.max(0),
        children: attributes.occupancy.children.max(0),
        infants: attributes.occupancy.infants.max(0),
        revised_at: moment(&attributes.inserted_at),
    })
}

fn read_revision(resource: Value) -> Result<Revision, Unreadable> {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let unreadable = Unreadable {
        revision_id: text(&resource["id"]),
        property_id: text(&resource["attributes"]["property_id"]),
    };
    serde_json::from_value::<RevisionResource>(resource)
        .ok()
        .and_then(|resource| revision_from(resource.attributes))
        .ok_or(unreadable)
}

fn titled(title: &str) -> String {
    let title = title.trim();
    let title = if title.is_empty() {
        "Better Guests stay"
    } else {
        title
    };
    title.chars().take(MAX_TITLE_CHARS).collect()
}

impl ChannexClient {
    pub fn new(address: &str, api_key: &str) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(REQUEST_DEADLINE)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("channel manager HTTP client"),
            address: address.trim_end_matches('/').to_owned(),
            api_key: api_key.to_owned(),
        }
    }

    fn request(&self, method: Method, path: &str) -> RequestBuilder {
        self.http
            .request(method, format!("{}/api/v1{path}", self.address))
            .header("user-api-key", &self.api_key)
            .header(reqwest::header::ACCEPT, "application/json")
    }

    async fn send<T: DeserializeOwned + Default>(
        &self,
        request: RequestBuilder,
    ) -> Result<T, Error> {
        let response = request.send().await.map_err(|_| Error::Unavailable)?;
        let status = response.status();
        let body = response.bytes().await.map_err(|_| Error::Unavailable)?;
        if body.len() > MAX_RESPONSE_BYTES {
            return Err(Error::Unavailable);
        }
        match status {
            StatusCode::OK | StatusCode::CREATED => {
                serde_json::from_slice(&body).map_err(|error| Error::Other(error.into()))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Error::Refused),
            StatusCode::NOT_FOUND => Err(Error::NotFound),
            StatusCode::UNPROCESSABLE_ENTITY | StatusCode::BAD_REQUEST => {
                let problem: Problem = serde_json::from_slice(&body).unwrap_or_default();
                let detail = problem.errors.get("details").cloned().unwrap_or_default();
                Err(Error::Invalid(
                    detail.to_string().chars().take(500).collect(),
                ))
            }
            _ => Err(Error::Unavailable),
        }
    }

    async fn create(&self, path: &str, body: Value) -> Result<String, Error> {
        let created: Created = self
            .send(self.request(Method::POST, path).json(&body))
            .await?;
        if safe_id(&created.data.id) {
            Ok(created.data.id)
        } else {
            Err(Error::Unavailable)
        }
    }

    async fn post_values(&self, path: &str, values: Vec<Value>) -> Result<(), Error> {
        if values.is_empty() {
            return Ok(());
        }
        let accepted: Accepted = self
            .send(
                self.request(Method::POST, path)
                    .json(&json!({ "values": values })),
            )
            .await?;
        match accepted.meta.warnings.first() {
            None => Ok(()),
            Some(warning) => Err(Error::Invalid(
                format!(
                    "{} of {} dates refused, first: {warning}",
                    accepted.meta.warnings.len(),
                    values.len()
                )
                .chars()
                .take(500)
                .collect(),
            )),
        }
    }
}

#[async_trait]
impl ChannelManager for ChannexClient {
    async fn create_property(&self, listing: &ListingFacts) -> Result<String, Error> {
        let mut property = json!({
            "title": titled(&listing.title),
            "currency": CURRENCY,
            "property_type": VACATION_RENTAL_TYPE,
            "settings": {
                "allow_availability_autoupdate_on_confirmation": true,
                "allow_availability_autoupdate_on_modification": false,
                "allow_availability_autoupdate_on_cancellation": false,
                "min_stay_type": "both",
            },
        });
        if !listing.city.trim().is_empty() {
            property["city"] = json!(listing.city.trim());
        }
        if listing.country_code.len() == 2 {
            property["country"] = json!(listing.country_code.to_ascii_uppercase());
        }
        if !listing.time_zone.is_empty() {
            property["timezone"] = json!(listing.time_zone);
        }
        self.create("/properties", json!({ "property": property }))
            .await
    }

    async fn create_room_type(
        &self,
        property_id: &str,
        listing: &ListingFacts,
    ) -> Result<String, Error> {
        let guests = listing.max_guests.max(1);
        self.create(
            "/room_types",
            json!({
                "room_type": {
                    "property_id": property_id,
                    "title": titled(&listing.title),
                    "count_of_rooms": 1,
                    "occ_adults": guests,
                    "occ_children": 0,
                    "occ_infants": 0,
                    "default_occupancy": guests,
                    "room_kind": "room",
                }
            }),
        )
        .await
    }

    async fn create_rate_plan(
        &self,
        property_id: &str,
        room_type_id: &str,
        listing: &ListingFacts,
    ) -> Result<String, Error> {
        self.create(
            "/rate_plans",
            json!({
                "rate_plan": {
                    "title": RATE_PLAN_TITLE,
                    "property_id": property_id,
                    "room_type_id": room_type_id,
                    "options": [{
                        "occupancy": listing.max_guests.max(1),
                        "is_primary": true,
                        "rate": 0,
                    }],
                    "currency": CURRENCY,
                    "sell_mode": "per_room",
                    "rate_mode": "manual",
                }
            }),
        )
        .await
    }

    async fn set_availability(
        &self,
        property: &ChannelProperty,
        nights: &[Night],
    ) -> Result<(), Error> {
        let values = nights
            .iter()
            .map(|night| {
                json!({
                    "property_id": property.property_id,
                    "room_type_id": property.room_type_id,
                    "date": night.date.to_string(),
                    "availability": i64::from(night.sellable),
                })
            })
            .collect();
        self.post_values("/availability", values).await
    }

    async fn set_rates(&self, property: &ChannelProperty, nights: &[Night]) -> Result<(), Error> {
        let values = nights
            .iter()
            .filter_map(|night| {
                Some(json!({
                    "property_id": property.property_id,
                    "rate_plan_id": property.rate_plan_id,
                    "date": night.date.to_string(),
                    "rate": cents_as_decimal(night.price_cents?),
                }))
            })
            .collect();
        self.post_values("/restrictions", values).await
    }

    async fn revision(&self, revision_id: &str) -> Result<Revision, Error> {
        if !safe_id(revision_id) {
            return Err(Error::NotFound);
        }
        let found: OneRevision = self
            .send(self.request(Method::GET, &format!("/booking_revisions/{revision_id}")))
            .await?;
        revision_from(found.data.attributes)
            .ok_or_else(|| Error::Invalid("unreadable booking revision".to_owned()))
    }

    async fn unacknowledged(&self) -> Result<Feed, Error> {
        let mut feed = Feed::default();
        let mut received = 0;
        let mut waiting = None;
        for page in 1..=MAX_FEED_PAGES {
            let found: RevisionFeed = match self
                .send(
                    self.request(Method::GET, "/booking_revisions/feed")
                        .query(&[
                            ("order[inserted_at]", "asc"),
                            ("pagination[page]", &page.to_string()),
                            ("pagination[limit]", &FEED_PAGE.to_string()),
                        ]),
                )
                .await
            {
                Ok(found) => found,
                Err(error) if page == 1 => return Err(error),
                Err(error) => {
                    tracing::warn!(%error, page, "channel manager booking feed stopped early");
                    return Ok(feed);
                }
            };
            let on_page = found.data.len();
            received += on_page;
            waiting = waiting.max(found.meta["total"].as_u64());
            for resource in found.data {
                match read_revision(resource) {
                    Ok(revision) => feed.revisions.push(revision),
                    Err(unreadable) => feed.unreadable.push(unreadable),
                }
            }
            feed.complete = match waiting {
                Some(total) => received as u64 >= total,
                None => on_page < FEED_PAGE,
            };
            if feed.complete || on_page == 0 {
                break;
            }
        }
        Ok(feed)
    }

    async fn acknowledge(&self, revision_id: &str) -> Result<(), Error> {
        if !safe_id(revision_id) {
            return Err(Error::NotFound);
        }
        let _: Value = self
            .send(self.request(
                Method::POST,
                &format!("/booking_revisions/{revision_id}/ack"),
            ))
            .await?;
        Ok(())
    }
}

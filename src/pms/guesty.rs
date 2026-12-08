use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant as Clock};

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::client::{
    FlexibleId, FlexibleNumber, Payload, cents, complete_each, detail_address, failed, fetch_token,
    get_json, new_api_client,
};
use super::countries::country_code;
use super::property_types::property_type_named;
use super::text::{first_filled, form_encode};
use super::{Credentials, Error, MAX_PROPERTIES, PLATFORM_CURRENCY, Property, Source};
use crate::listings::{Address, ListingType};

const GUESTY_ADDRESS: &str = "https://open-api.guesty.com";
const PAGE_SIZE: usize = 100;
const FIELDS: &str = "_id title nickname publicDescription address propertyType roomType accommodates bedrooms beds bathrooms prices pictures";
const TOKEN_EXPIRY_MARGIN: Duration = Duration::from_secs(5 * 60);
const MAX_CACHED_TOKENS: usize = 1000;
const TOKEN_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

struct CachedToken {
    value: String,
    expires: Clock,
}

type TokenSlot = Arc<Mutex<Option<CachedToken>>>;

pub struct GuestySource {
    client: reqwest::Client,
    address: String,
    tokens: Mutex<HashMap<[u8; 32], TokenSlot>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PublicDescription {
    summary: String,
    space: String,
    neighborhood: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct GuestyAddress {
    street: String,
    city: String,
    state: String,
    zipcode: FlexibleId,
    country: String,
    #[serde(rename = "lat")]
    latitude: FlexibleNumber,
    #[serde(rename = "lng")]
    longitude: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Prices {
    #[serde(rename = "basePrice")]
    base: FlexibleNumber,
    currency: String,
    #[serde(rename = "basePriceUSD")]
    base_usd: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Picture {
    large: String,
    original: String,
    regular: String,
    thumbnail: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct GuestyListing {
    #[serde(rename = "_id")]
    id: String,
    title: String,
    nickname: String,
    #[serde(rename = "publicDescription")]
    description: PublicDescription,
    address: GuestyAddress,
    #[serde(rename = "propertyType")]
    property_type: String,
    #[serde(rename = "roomType")]
    room_type: String,
    accommodates: FlexibleNumber,
    bedrooms: FlexibleNumber,
    beds: FlexibleNumber,
    bathrooms: FlexibleNumber,
    prices: Prices,
    pictures: Vec<Picture>,
}

#[derive(Default, Deserialize)]
#[serde(try_from = "Value")]
pub(super) struct GuestyPage(pub(super) Vec<GuestyListing>);

#[derive(Default, Deserialize)]
#[serde(default)]
struct WrappedPage {
    results: Vec<GuestyListing>,
}

impl TryFrom<Value> for GuestyPage {
    type Error = serde_json::Error;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        if value.is_array() {
            serde_json::from_value(value).map(Self)
        } else {
            serde_json::from_value::<WrappedPage>(value).map(|page| Self(page.results))
        }
    }
}

impl Payload for GuestyPage {
    fn accepts(value: &Value) -> bool {
        value.is_array() || value.is_object()
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Space {
    beds: HashMap<String, FlexibleNumber>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Spaces {
    spaces: Vec<Space>,
    #[serde(rename = "bathrooms")]
    baths: HashMap<String, FlexibleNumber>,
}

impl Payload for Spaces {}

impl Default for GuestySource {
    fn default() -> Self {
        Self::new()
    }
}

impl GuestySource {
    pub fn new() -> Self {
        Self {
            client: new_api_client(),
            address: GUESTY_ADDRESS.to_owned(),
            tokens: Mutex::new(HashMap::new()),
        }
    }

    pub fn with_base_url(mut self, address: impl Into<String>) -> Self {
        self.address = address.into();
        self
    }

    #[cfg(test)]
    pub(super) async fn cached_tokens(&self) -> usize {
        self.tokens.lock().await.len()
    }

    async fn token(&self, credentials: &Credentials, deadline: Instant) -> Result<String, Error> {
        let slot = self.slot(token_key(credentials)).await;
        let mut cached = slot.lock().await;
        if let Some(held) = cached.as_ref()
            && Clock::now() < held.expires
        {
            return Ok(held.value.clone());
        }
        let form = form_encode(&[
            ("grant_type", "client_credentials"),
            ("scope", "open-api"),
            ("client_id", &credentials.account),
            ("client_secret", &credentials.secret),
        ]);
        let request = self
            .client
            .post(format!("{}/oauth2/token", self.address))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form);
        let token = fetch_token(&self.client, request, deadline).await?;
        let granted = u64::try_from(token.expires_in)
            .ok()
            .filter(|seconds| *seconds > 0)
            .map_or(TOKEN_LIFETIME, Duration::from_secs);
        let now = Clock::now();
        let expires = now
            .checked_add(granted.saturating_sub(TOKEN_EXPIRY_MARGIN))
            .unwrap_or(now);
        let value = token.access_token.clone();
        *cached = Some(CachedToken { value, expires });
        Ok(token.access_token)
    }

    async fn slot(&self, key: [u8; 32]) -> TokenSlot {
        let mut tokens = self.tokens.lock().await;
        if tokens.len() >= MAX_CACHED_TOKENS && !tokens.contains_key(&key) {
            tokens.clear();
        }
        tokens.entry(key).or_default().clone()
    }

    async fn forget(&self, credentials: &Credentials) {
        self.tokens.lock().await.remove(&token_key(credentials));
    }

    async fn complete_spaces(
        &self,
        authorization: &str,
        property: &mut Property,
        deadline: Instant,
    ) -> Result<(), Error> {
        if property.beds > 0 && property.bathrooms > 0.0 {
            return Ok(());
        }
        let address = detail_address(
            &self.address,
            "/v1/properties/spaces/unit-type/",
            &property.id,
            "",
        )
        .ok_or_else(|| failed("unusable property id"))?;
        let headers = [("authorization", authorization)];
        let response: Spaces = get_json(&self.client, &address, &headers, deadline).await?;
        let beds: f64 = response
            .spaces
            .iter()
            .map(|space| sum_of(&space.beds))
            .fold(0.0, |total, count| total + count);
        if property.beds < 1 {
            property.beds = beds as i64;
        }
        if property.bathrooms <= 0.0 {
            property.bathrooms = sum_of(&response.baths);
        }
        Ok(())
    }
}

fn sum_of(counts: &HashMap<String, FlexibleNumber>) -> f64 {
    counts.values().fold(0.0, |total, count| total + count.0)
}

fn token_key(credentials: &Credentials) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(credentials.account.as_bytes());
    digest.update([0]);
    digest.update(credentials.secret.as_bytes());
    digest.finalize().into()
}

#[async_trait]
impl Source for GuestySource {
    async fn properties(
        &self,
        credentials: &Credentials,
        deadline: Instant,
    ) -> Result<Vec<Property>, Error> {
        let token = self.token(credentials, deadline).await?;
        let authorization = format!("Bearer {token}");
        let headers = [("authorization", authorization.as_str())];
        let mut properties = Vec::new();
        while properties.len() < MAX_PROPERTIES {
            let query = form_encode(&[
                ("limit", &PAGE_SIZE.to_string()),
                ("skip", &properties.len().to_string()),
                ("fields", FIELDS),
            ]);
            let address = format!("{}/v1/listings?{query}", self.address);
            let page = get_json::<GuestyPage>(&self.client, &address, &headers, deadline).await;
            let page = match page {
                Ok(GuestyPage(page)) => page,
                Err(error) => {
                    if matches!(error, Error::CredentialsRefused) {
                        self.forget(credentials).await;
                    }
                    return Err(error);
                }
            };
            let received = page.len();
            properties.extend(page.into_iter().map(GuestyListing::property));
            if received < PAGE_SIZE {
                break;
            }
        }
        let authorization = authorization.as_str();
        let (properties, _) = complete_each(properties, |mut property| async move {
            let result = self
                .complete_spaces(authorization, &mut property, deadline)
                .await;
            (property, result)
        })
        .await;
        Ok(properties)
    }
}

fn room_type(name: &str) -> ListingType {
    match name {
        "Entire home/apt" => ListingType::ENTIRE_PLACE,
        "Private room" => ListingType::PRIVATE_ROOM,
        "Shared room" => ListingType::SHARED_ROOM,
        _ => ListingType::default(),
    }
}

impl GuestyListing {
    fn nightly_price(&self) -> (FlexibleNumber, String) {
        if !self.prices.currency.eq_ignore_ascii_case(PLATFORM_CURRENCY)
            && self.prices.base_usd.0 > 0.0
        {
            return (self.prices.base_usd, PLATFORM_CURRENCY.to_owned());
        }
        (self.prices.base, self.prices.currency.clone())
    }

    pub(super) fn property(self) -> Property {
        let (price, currency) = self.nightly_price();
        let photo_urls = self
            .pictures
            .iter()
            .map(|picture| {
                first_filled(&[
                    &picture.large,
                    &picture.original,
                    &picture.regular,
                    &picture.thumbnail,
                ])
            })
            .filter(|address| !address.is_empty())
            .collect();
        let paragraphs: Vec<&str> = [
            &self.description.summary,
            &self.description.space,
            &self.description.neighborhood,
        ]
        .into_iter()
        .filter(|paragraph| !paragraph.trim().is_empty())
        .map(String::as_str)
        .collect();
        Property {
            title: first_filled(&[&self.title, &self.nickname]),
            description: paragraphs.join("\n\n"),
            address: Address {
                country_code: country_code(&self.address.country),
                line1: self.address.street,
                city: self.address.city,
                region: self.address.state,
                postal_code: self.address.zipcode.0,
                latitude: self.address.latitude.0,
                longitude: self.address.longitude.0,
                ..Address::default()
            },
            listing_type: room_type(&self.room_type),
            property_type: property_type_named(&self.property_type),
            max_guests: self.accommodates.0 as i64,
            bedrooms: self.bedrooms.0 as i64,
            beds: self.beds.0 as i64,
            bathrooms: self.bathrooms.0,
            nightly_cents: cents(price),
            currency,
            photo_urls,
            id: self.id,
        }
    }
}

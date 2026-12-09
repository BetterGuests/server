use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use tokio::time::Instant;

use super::client::{
    FlexibleId, FlexibleNumber, Payload, cents, fetch_token, get_json, go_order, new_api_client,
    within,
};
use super::countries::country_code;
use super::property_types::property_type_named;
use super::text::{first_filled, form_encode, go_lower};
use super::{Credentials, Error, MAX_PROPERTIES, Property, Source};
use crate::listings::{Address, ListingType};

const HOSTAWAY_ADDRESS: &str = "https://api.hostaway.com";
const PAGE_SIZE: usize = 100;
const TOKEN_SETTLE_TIME: Duration = Duration::from_secs(1);

pub struct HostawaySource {
    client: reqwest::Client,
    address: String,
    token_settle_time: Duration,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BedType {
    quantity: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListingImage {
    url: String,
    #[serde(rename = "sortOrder")]
    order: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct HostawayListing {
    id: FlexibleId,
    name: String,
    #[serde(rename = "externalListingName")]
    public_name: String,
    description: String,
    #[serde(rename = "airbnbSummary")]
    summary: String,
    #[serde(rename = "address")]
    full_address: String,
    street: String,
    city: String,
    state: String,
    zipcode: String,
    #[serde(rename = "countryCode")]
    country_code: String,
    country: String,
    #[serde(rename = "lat")]
    latitude: FlexibleNumber,
    #[serde(rename = "lng")]
    longitude: FlexibleNumber,
    #[serde(rename = "propertyTypeId")]
    property_type: FlexibleId,
    #[serde(rename = "roomType")]
    room_type: String,
    #[serde(rename = "personCapacity")]
    capacity: FlexibleNumber,
    #[serde(rename = "bedroomsNumber")]
    bedrooms: FlexibleNumber,
    #[serde(rename = "bedsNumber")]
    beds: FlexibleNumber,
    #[serde(rename = "bathroomsNumber")]
    bathrooms: FlexibleNumber,
    price: FlexibleNumber,
    #[serde(rename = "currencyCode")]
    currency: String,
    #[serde(rename = "listingBedTypes")]
    bed_types: Vec<BedType>,
    #[serde(rename = "listingImages")]
    images: Vec<ListingImage>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ListingPage {
    result: Vec<HostawayListing>,
}

impl Payload for ListingPage {}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TypeEntry {
    id: FlexibleId,
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct TypeList {
    result: Vec<TypeEntry>,
}

impl Payload for TypeList {}

impl Default for HostawaySource {
    fn default() -> Self {
        Self::new()
    }
}

impl HostawaySource {
    pub fn new() -> Self {
        Self {
            client: new_api_client(),
            address: HOSTAWAY_ADDRESS.to_owned(),
            token_settle_time: TOKEN_SETTLE_TIME,
        }
    }

    pub fn with_base_url(mut self, address: impl Into<String>) -> Self {
        self.address = address.into();
        self
    }

    pub fn with_token_settle_time(mut self, settle: Duration) -> Self {
        self.token_settle_time = settle;
        self
    }

    async fn sign_in(&self, credentials: &Credentials, deadline: Instant) -> Result<String, Error> {
        let form = form_encode(&[
            ("grant_type", "client_credentials"),
            ("client_id", &credentials.account),
            ("client_secret", &credentials.secret),
            ("scope", "general"),
        ]);
        let request = self
            .client
            .post(format!("{}/v1/accessTokens", self.address))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(form);
        let token = fetch_token(&self.client, request, deadline).await?;
        within(deadline, async {
            tokio::time::sleep(self.token_settle_time).await;
            Ok(())
        })
        .await?;
        Ok(format!("Bearer {}", token.access_token))
    }

    async fn property_types(
        &self,
        headers: &[(&str, &str)],
        deadline: Instant,
    ) -> HashMap<FlexibleId, String> {
        let address = format!("{}/v1/propertyTypes", self.address);
        get_json::<TypeList>(&self.client, &address, headers, deadline)
            .await
            .map(|list| {
                list.result
                    .into_iter()
                    .map(|entry| (entry.id, entry.name))
                    .collect()
            })
            .unwrap_or_default()
    }
}

#[async_trait]
impl Source for HostawaySource {
    async fn properties(
        &self,
        credentials: &Credentials,
        deadline: Instant,
    ) -> Result<Vec<Property>, Error> {
        let authorization = self.sign_in(credentials, deadline).await?;
        let headers = [("authorization", authorization.as_str())];
        let mut found = Vec::new();
        while found.len() < MAX_PROPERTIES {
            let address = format!(
                "{}/v1/listings?includeResources=1&specialStatus%5B%5D=active&limit={PAGE_SIZE}&offset={}",
                self.address,
                found.len()
            );
            let page: ListingPage = get_json(&self.client, &address, &headers, deadline).await?;
            let received = page.result.len();
            found.extend(page.result);
            if received < PAGE_SIZE {
                break;
            }
        }
        let types = self.property_types(&headers, deadline).await;
        Ok(found
            .into_iter()
            .map(|listing| listing.property(&types))
            .collect())
    }
}

fn room_type(name: &str) -> ListingType {
    match name {
        "entire_home" => ListingType::ENTIRE_PLACE,
        "private_room" => ListingType::PRIVATE_ROOM,
        "shared_room" => ListingType::SHARED_ROOM,
        _ => ListingType::default(),
    }
}

impl HostawayListing {
    pub(super) fn property(mut self, types: &HashMap<FlexibleId, String>) -> Property {
        let beds = self.bed_count();
        self.images
            .sort_by(|first, second| go_order(first.order.0, second.order.0));
        let street = street_from(&self.full_address, &self.city);
        let country = first_filled(&[&self.country_code, &self.country]);
        Property {
            id: self.id.0,
            title: first_filled(&[&self.public_name, &self.name]),
            description: first_filled(&[&self.description, &self.summary]),
            address: Address {
                line1: first_filled(&[&self.street, &street]),
                city: self.city,
                region: self.state,
                postal_code: self.zipcode,
                country_code: country_code(&country),
                latitude: self.latitude.0,
                longitude: self.longitude.0,
                ..Address::default()
            },
            listing_type: room_type(&self.room_type),
            property_type: property_type_named(
                types.get(&self.property_type).map_or("", String::as_str),
            ),
            max_guests: self.capacity.0 as i64,
            bedrooms: self.bedrooms.0 as i64,
            beds,
            bathrooms: self.bathrooms.0,
            nightly_cents: cents(self.price),
            currency: self.currency,
            photo_urls: self
                .images
                .into_iter()
                .map(|image| image.url)
                .filter(|url| !url.is_empty())
                .collect(),
        }
    }

    fn bed_count(&self) -> i64 {
        if self.beds.0 >= 1.0 {
            return self.beds.0 as i64;
        }
        self.bed_types.iter().fold(0, |total: i64, bed| {
            total.wrapping_add(bed.quantity.0 as i64)
        })
    }
}

pub(super) fn street_from(full_address: &str, city: &str) -> String {
    match full_address.split_once(',') {
        Some((street, _)) if go_lower(street.trim()) != go_lower(city.trim()) => {
            street.trim().to_owned()
        }
        _ => String::new(),
    }
}

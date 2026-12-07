use std::collections::HashMap;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, USER_AGENT};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::time::Instant;

use super::client::{FlexibleId, FlexibleNumber, Payload, fetch_token, get_json, new_api_client};
use super::countries::country_code;
use super::property_types::property_type_named;
use super::text::{first_filled, form_encode};
use super::{Authorizer, Credentials, Error, MAX_PROPERTIES, Property, Source};
use crate::listings::{Address, ListingType};

const OWNERREZ_ADDRESS: &str = "https://api.ownerrez.com";
const OWNERREZ_AUTH_ADDRESS: &str = "https://app.ownerrez.com";
const PAGE_SIZE: usize = 100;
const MAX_PAGES: usize = 10;

pub struct OwnerRezSource {
    client: reqwest::Client,
    address: String,
    auth_address: String,
    client_id: String,
    client_secret: String,
    redirect: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OwnerRezStreet {
    street1: String,
    street2: String,
    city: String,
    state: String,
    province: String,
    #[serde(rename = "postal_code")]
    postal: FlexibleId,
    country: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct OwnerRezProperty {
    id: FlexibleId,
    name: String,
    #[serde(rename = "external_name")]
    public_name: String,
    active: Option<bool>,
    address: OwnerRezStreet,
    latitude: FlexibleNumber,
    longitude: FlexibleNumber,
    property_type: String,
    max_guests: FlexibleNumber,
    bedrooms: FlexibleNumber,
    bathrooms: FlexibleNumber,
    #[serde(rename = "bathrooms_full")]
    full_baths: FlexibleNumber,
    #[serde(rename = "bathrooms_half")]
    half_baths: FlexibleNumber,
    #[serde(rename = "thumbnail_url_large")]
    thumbnail: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Descriptions {
    #[serde(rename = "short_description")]
    short: String,
    description: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Room {
    #[serde(rename = "total_beds")]
    beds: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Photo {
    #[serde(rename = "original_url")]
    original: String,
    #[serde(rename = "large_url")]
    large: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct OwnerRezListing {
    property_id: FlexibleId,
    #[serde(rename = "property_space_type")]
    space_type: String,
    descriptions: Descriptions,
    rooms: Vec<Room>,
    photos: Vec<Photo>,
}

#[derive(Deserialize)]
#[serde(default, bound(deserialize = "Item: DeserializeOwned"))]
struct Page<Item> {
    items: Vec<Item>,
    #[serde(rename = "next_page_url")]
    next: String,
}

impl<Item> Default for Page<Item> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            next: String::new(),
        }
    }
}

impl<Item: DeserializeOwned> Payload for Page<Item> {}

impl OwnerRezSource {
    pub fn new(
        client_id: impl Into<String>,
        client_secret: impl Into<String>,
        redirect: impl Into<String>,
    ) -> Self {
        Self {
            client: new_api_client(),
            address: OWNERREZ_ADDRESS.to_owned(),
            auth_address: OWNERREZ_AUTH_ADDRESS.to_owned(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
            redirect: redirect.into(),
        }
    }

    pub fn with_base_url(mut self, address: impl Into<String>) -> Self {
        self.address = address.into();
        self
    }

    pub fn with_auth_url(mut self, address: impl Into<String>) -> Self {
        self.auth_address = address.into();
        self
    }

    fn user_agent(&self) -> String {
        format!("BetterGuests/1.0 ({})", self.client_id)
    }

    async fn items<Item: DeserializeOwned + Send>(
        &self,
        headers: &[(&str, &str)],
        mut path: String,
        deadline: Instant,
    ) -> (Vec<Item>, Result<(), Error>) {
        let mut items = Vec::new();
        for _ in 0..MAX_PAGES {
            let address = format!("{}{path}", self.address);
            let page = get_json::<Page<Item>>(&self.client, &address, headers, deadline).await;
            let page = match page {
                Ok(page) => page,
                Err(error) => return (items, Err(error)),
            };
            items.extend(page.items);
            if !page.next.starts_with('/') || items.len() >= MAX_PROPERTIES * 2 {
                break;
            }
            path = page.next;
        }
        (items, Ok(()))
    }
}

#[async_trait]
impl Authorizer for OwnerRezSource {
    fn authorize_url(&self, state: &str) -> String {
        let query = form_encode(&[
            ("response_type", "code"),
            ("client_id", &self.client_id),
            ("redirect_uri", &self.redirect),
            ("state", state),
        ]);
        format!("{}/oauth/authorize?{query}", self.auth_address)
    }

    async fn exchange(&self, code: &str, deadline: Instant) -> Result<String, Error> {
        let form = form_encode(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", &self.redirect),
        ]);
        let basic = STANDARD.encode(format!("{}:{}", self.client_id, self.client_secret));
        let request = self
            .client
            .post(format!("{}/oauth/token", self.address))
            .header(AUTHORIZATION, format!("Basic {basic}"))
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header(USER_AGENT, self.user_agent())
            .body(form);
        Ok(fetch_token(&self.client, request, deadline)
            .await?
            .access_token)
    }
}

#[async_trait]
impl Source for OwnerRezSource {
    async fn properties(
        &self,
        credentials: &Credentials,
        deadline: Instant,
    ) -> Result<Vec<Property>, Error> {
        let authorization = format!("Bearer {}", credentials.secret);
        let agent = self.user_agent();
        let headers = [
            ("authorization", authorization.as_str()),
            ("user-agent", agent.as_str()),
        ];
        let path = format!("/v2/properties?limit={PAGE_SIZE}");
        let (found, listed) = self
            .items::<OwnerRezProperty>(&headers, path, deadline)
            .await;
        listed?;
        let path = format!(
            "/v2/listings?includeRooms=true&includeImages=true&includeDescriptions=text&limit={PAGE_SIZE}"
        );
        let (details, detailed) = self
            .items::<OwnerRezListing>(&headers, path, deadline)
            .await;
        if let Err(Error::ProviderBusy) = detailed {
            return Err(Error::ProviderBusy);
        }
        let by_property: HashMap<FlexibleId, OwnerRezListing> = details
            .into_iter()
            .map(|listing| (listing.property_id.clone(), listing))
            .collect();
        let none = OwnerRezListing::default();
        Ok(found
            .into_iter()
            .filter(|entry| entry.active != Some(false))
            .map(|entry| {
                let listing = by_property.get(&entry.id).unwrap_or(&none);
                let mut property = entry.property();
                listing.add_to(&mut property);
                property
            })
            .collect())
    }
}

impl OwnerRezProperty {
    pub(super) fn property(self) -> Property {
        let bathrooms = self.bathroom_count();
        let address = self.address;
        Property {
            id: self.id.0,
            title: first_filled(&[&self.public_name, &self.name]),
            address: Address {
                region: first_filled(&[&address.state, &address.province]),
                country_code: country_code(&address.country),
                line1: address.street1,
                line2: address.street2,
                city: address.city,
                postal_code: address.postal.0,
                latitude: self.latitude.0,
                longitude: self.longitude.0,
                ..Address::default()
            },
            property_type: property_type_named(&self.property_type),
            max_guests: self.max_guests.0 as i64,
            bedrooms: self.bedrooms.0 as i64,
            bathrooms,
            photo_urls: Some(self.thumbnail)
                .filter(|url| !url.is_empty())
                .into_iter()
                .collect(),
            ..Property::default()
        }
    }

    fn bathroom_count(&self) -> f64 {
        let split = self.full_baths.0 + self.half_baths.0 / 2.0;
        if split > 0.0 { split } else { self.bathrooms.0 }
    }
}

fn space_type(name: &str) -> ListingType {
    match name {
        "entire_home" => ListingType::ENTIRE_PLACE,
        "private_room" => ListingType::PRIVATE_ROOM,
        "shared_room" => ListingType::SHARED_ROOM,
        _ => ListingType::default(),
    }
}

impl OwnerRezListing {
    fn add_to(&self, property: &mut Property) {
        property.listing_type = space_type(&self.space_type);
        property.description =
            first_filled(&[&self.descriptions.description, &self.descriptions.short]);
        property.beds = self.rooms.iter().fold(property.beds, |total, room| {
            total.wrapping_add(room.beds.0 as i64)
        });
        let photos: Vec<String> = self
            .photos
            .iter()
            .map(|photo| first_filled(&[&photo.large, &photo.original]))
            .filter(|address| !address.is_empty())
            .collect();
        if !photos.is_empty() {
            property.photo_urls = photos;
        }
    }
}

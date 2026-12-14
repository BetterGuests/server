use std::collections::BTreeMap;

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde::Deserialize;
use tokio::time::Instant;
use unicode_general_category::{GeneralCategory, get_general_category};

use super::client::{
    FlexibleId, FlexibleNumber, Payload, complete_each, detail_address, failed, fetch_token,
    get_json, go_order, new_api_client, whole_cents,
};
use super::countries::country_code;
use super::property_types::property_type_named;
use super::text::{first_filled, form_encode, go_lower};
use super::{Authorizer, Credentials, Error, MAX_PROPERTIES, Property, Source};
use crate::listings::{Address, ListingType};

const HOSPITABLE_ADDRESS: &str = "https://public.api.hospitable.com";
const HOSPITABLE_AUTH_ADDRESS: &str = "https://auth.hospitable.com";
const PAGE_SIZE: usize = 100;

pub struct HospitableSource {
    client: reqwest::Client,
    address: String,
    auth_address: String,
    client_id: String,
    client_secret: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Coordinates {
    latitude: FlexibleNumber,
    longitude: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HospitableStreet {
    number: FlexibleId,
    street: String,
    city: String,
    state: String,
    postcode: FlexibleId,
    country: String,
    country_name: String,
    coordinates: Coordinates,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Capacity {
    max: FlexibleNumber,
    bedrooms: FlexibleNumber,
    beds: FlexibleNumber,
    bathrooms: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct HospitableProperty {
    id: FlexibleId,
    name: String,
    public_name: String,
    summary: String,
    description: String,
    picture: String,
    currency: String,
    address: HospitableStreet,
    property_type: String,
    room_type: String,
    capacity: Capacity,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PropertyPage {
    data: Vec<HospitableProperty>,
}

impl Payload for PropertyPage {}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BasePrice {
    amount: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PricingData {
    currency: String,
    #[serde(rename = "base_nightly_price")]
    base: BasePrice,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Pricing {
    data: PricingData,
}

impl Payload for Pricing {}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Image {
    url: String,
    order: FlexibleNumber,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Images {
    data: Vec<Image>,
}

impl Payload for Images {}

impl HospitableSource {
    pub fn new(client_id: impl Into<String>, client_secret: impl Into<String>) -> Self {
        Self {
            client: new_api_client(),
            address: HOSPITABLE_ADDRESS.to_owned(),
            auth_address: HOSPITABLE_AUTH_ADDRESS.to_owned(),
            client_id: client_id.into(),
            client_secret: client_secret.into(),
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

    async fn add_price(&self, authorization: &str, property: &mut Property, deadline: Instant) {
        let Some(address) =
            detail_address(&self.address, "/v2/properties/", &property.id, "/pricing")
        else {
            return;
        };
        let headers = [("authorization", authorization)];
        let Ok(response) = get_json::<Pricing>(&self.client, &address, &headers, deadline).await
        else {
            return;
        };
        property.nightly_cents = whole_cents(response.data.base.amount);
        property.currency = first_filled(&[&response.data.currency, &property.currency]);
    }

    async fn add_photos(&self, authorization: &str, property: &mut Property, deadline: Instant) {
        let Some(address) =
            detail_address(&self.address, "/v2/properties/", &property.id, "/images")
        else {
            return;
        };
        let headers = [("authorization", authorization)];
        let Ok(mut response) = get_json::<Images>(&self.client, &address, &headers, deadline).await
        else {
            return;
        };
        response
            .data
            .sort_by(|first, second| go_order(first.order.0, second.order.0));
        let photos: Vec<String> = response
            .data
            .into_iter()
            .map(|image| image.url)
            .filter(|url| !url.is_empty())
            .collect();
        if !photos.is_empty() {
            property.photo_urls = photos;
        }
    }
}

#[async_trait]
impl Authorizer for HospitableSource {
    fn authorize_url(&self, state: &str) -> String {
        let query = form_encode(&[
            ("client_id", &self.client_id),
            ("response_type", "code"),
            ("state", state),
        ]);
        format!("{}/oauth/authorize?{query}", self.auth_address)
    }

    async fn exchange(&self, code: &str, deadline: Instant) -> Result<String, Error> {
        let body = serde_json::to_vec(&BTreeMap::from([
            ("client_id", self.client_id.as_str()),
            ("client_secret", self.client_secret.as_str()),
            ("grant_type", "authorization_code"),
            ("code", code),
        ]))
        .map_err(failed)?;
        let request = self
            .client
            .post(format!("{}/oauth/token", self.auth_address))
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        Ok(fetch_token(&self.client, request, deadline)
            .await?
            .access_token)
    }
}

#[async_trait]
impl Source for HospitableSource {
    async fn properties(
        &self,
        credentials: &Credentials,
        deadline: Instant,
    ) -> Result<Vec<Property>, Error> {
        let authorization = format!("Bearer {}", credentials.secret);
        let headers = [("authorization", authorization.as_str())];
        let mut properties = Vec::new();
        let mut page = 1;
        while properties.len() < MAX_PROPERTIES {
            let address = format!(
                "{}/v2/properties?page={page}&per_page={PAGE_SIZE}",
                self.address
            );
            let response: PropertyPage =
                get_json(&self.client, &address, &headers, deadline).await?;
            let received = response.data.len();
            properties.extend(response.data.into_iter().map(HospitableProperty::property));
            if received < PAGE_SIZE {
                break;
            }
            page += 1;
        }
        let authorization = authorization.as_str();
        let (properties, _) = complete_each(properties, |mut property| async move {
            self.add_price(authorization, &mut property, deadline).await;
            self.add_photos(authorization, &mut property, deadline)
                .await;
            (property, Ok(()))
        })
        .await;
        Ok(properties)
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

impl HospitableProperty {
    fn property(self) -> Property {
        let (line1, line2) = street_lines(&self.address.number.0, &self.address.street);
        let country = first_filled(&[&self.address.country, &self.address.country_name]);
        Property {
            id: self.id.0,
            title: first_filled(&[&self.public_name, &self.name]),
            description: first_filled(&[&self.description, &self.summary]),
            address: Address {
                line1,
                line2,
                city: self.address.city,
                region: self.address.state,
                postal_code: self.address.postcode.0,
                country_code: country_code(&country),
                latitude: self.address.coordinates.latitude.0,
                longitude: self.address.coordinates.longitude.0,
                ..Address::default()
            },
            listing_type: room_type(&go_lower(&self.room_type)),
            property_type: property_type_named(&self.property_type),
            max_guests: self.capacity.max.0 as i64,
            bedrooms: self.capacity.bedrooms.0 as i64,
            beds: self.capacity.beds.0 as i64,
            bathrooms: self.capacity.bathrooms.0,
            nightly_cents: 0,
            currency: self.currency,
            photo_urls: Some(self.picture)
                .filter(|picture| !picture.is_empty())
                .into_iter()
                .collect(),
        }
    }
}

pub(super) fn street_lines(number: &str, street: &str) -> (String, String) {
    let (number, street) = (number.trim(), street.trim());
    if street.is_empty() || number.is_empty() {
        return (street.to_owned(), String::new());
    }
    let starts_with_digit = street
        .chars()
        .next()
        .is_some_and(|first| get_general_category(first) == GeneralCategory::DecimalNumber);
    if starts_with_digit {
        return (street.to_owned(), number.to_owned());
    }
    (format!("{number} {street}"), String::new())
}

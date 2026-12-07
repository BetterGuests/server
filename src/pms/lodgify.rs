use async_trait::async_trait;
use serde::Deserialize;
use tokio::time::Instant;

use super::client::{
    FlexibleId, FlexibleNumber, Payload, complete_each, detail_address, get_json, new_api_client,
};
use super::countries::country_code;
use super::text::{first_filled, with_scheme};
use super::{Credentials, Error, MAX_PROPERTIES, Property, Source};
use crate::listings::Address;

const LODGIFY_ADDRESS: &str = "https://api.lodgify.com";
const PAGE_SIZE: usize = 50;

pub struct LodgifySource {
    client: reqwest::Client,
    address: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct LodgifyProperty {
    id: FlexibleId,
    name: String,
    description: String,
    address: String,
    zip: String,
    city: String,
    state: String,
    country_code: String,
    country: String,
    latitude: FlexibleNumber,
    longitude: FlexibleNumber,
    image_url: String,
    #[serde(rename = "is_active")]
    active: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct RoomImage {
    url: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct LodgifyRoom {
    description: String,
    image_url: String,
    max_people: FlexibleNumber,
    bedrooms: FlexibleNumber,
    bathrooms: FlexibleNumber,
    images: Vec<RoomImage>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PropertyPage {
    items: Vec<LodgifyProperty>,
}

impl Payload for PropertyPage {}

impl Default for LodgifySource {
    fn default() -> Self {
        Self::new()
    }
}

impl LodgifySource {
    pub fn new() -> Self {
        Self {
            client: new_api_client(),
            address: LODGIFY_ADDRESS.to_owned(),
        }
    }

    pub fn with_base_url(mut self, address: impl Into<String>) -> Self {
        self.address = address.into();
        self
    }

    async fn complete_rooms(
        &self,
        key: &str,
        property: &mut Property,
        deadline: Instant,
    ) -> Result<(), Error> {
        let Some(address) =
            detail_address(&self.address, "/v2/properties/", &property.id, "/rooms")
        else {
            return Ok(());
        };
        let headers = [("x-apikey", key)];
        match get_json::<Vec<LodgifyRoom>>(&self.client, &address, &headers, deadline).await {
            Ok(rooms) => {
                add_rooms(property, &rooms);
                Ok(())
            }
            Err(Error::ProviderBusy) => Err(Error::ProviderBusy),
            Err(_) => Ok(()),
        }
    }
}

#[async_trait]
impl Source for LodgifySource {
    async fn properties(
        &self,
        credentials: &Credentials,
        deadline: Instant,
    ) -> Result<Vec<Property>, Error> {
        let key = credentials.secret.as_str();
        let headers = [("x-apikey", key)];
        let mut properties = Vec::new();
        let mut page = 1;
        while properties.len() < MAX_PROPERTIES {
            let address = format!(
                "{}/v2/properties?page={page}&size={PAGE_SIZE}&includeInOut=false",
                self.address
            );
            let response: PropertyPage =
                get_json(&self.client, &address, &headers, deadline).await?;
            let received = response.items.len();
            properties.extend(
                response
                    .items
                    .into_iter()
                    .filter(|found| found.active != Some(false))
                    .map(LodgifyProperty::property),
            );
            if received < PAGE_SIZE {
                break;
            }
            page += 1;
        }
        let (properties, completed) = complete_each(properties, |mut property| async move {
            let result = self.complete_rooms(key, &mut property, deadline).await;
            (property, result)
        })
        .await;
        completed?;
        Ok(properties)
    }
}

impl LodgifyProperty {
    fn property(self) -> Property {
        let country = first_filled(&[&self.country_code, &self.country]);
        Property {
            id: self.id.0,
            title: self.name,
            description: self.description,
            address: Address {
                line1: self.address,
                city: self.city,
                region: self.state,
                postal_code: self.zip,
                country_code: country_code(&country),
                latitude: self.latitude.0,
                longitude: self.longitude.0,
                ..Address::default()
            },
            photo_urls: Some(self.image_url)
                .filter(|url| !url.is_empty())
                .map(|url| with_scheme(&url))
                .into_iter()
                .collect(),
            ..Property::default()
        }
    }
}

pub(super) fn add_rooms(property: &mut Property, rooms: &[LodgifyRoom]) {
    if let [room] = rooms {
        property.max_guests = room.max_people.0 as i64;
        property.bedrooms = room.bedrooms.0 as i64;
        property.bathrooms = room.bathrooms.0;
        property.description = first_filled(&[&property.description, &room.description]);
    }
    for room in rooms {
        add_photo(property, &room.image_url);
        for image in &room.images {
            add_photo(property, &image.url);
        }
    }
}

fn add_photo(property: &mut Property, address: &str) {
    let address = with_scheme(address);
    if !address.is_empty() && !property.photo_urls.contains(&address) {
        property.photo_urls.push(address);
    }
}

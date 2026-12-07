use std::time::Duration;

use async_trait::async_trait;
use reqwest::header;
use serde::Deserialize;
use serde_json::value::RawValue;

use super::{
    Category, ENOUGH_PLACES, Error, GeoapifyConfig, Place, PlaceSource, Point, SEARCH_RADII_METERS,
    SOURCE_PLACE_LIMIT,
};
use crate::agent_oauth::go_url::QueryValues;
use crate::web;

const PLACES_PATH: &str = "/v2/places";
const TIMEOUT: Duration = Duration::from_secs(6);
const MAX_RESPONSE_BYTES: usize = 4 << 20;
const DETAIL_SEPARATOR: &str = " · ";
const CATEGORY_SEPARATOR: char = '.';

#[derive(Default, Deserialize)]
#[serde(default)]
struct Body {
    #[serde(deserialize_with = "web::null_as_default")]
    features: Vec<Option<Feature>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Feature {
    #[serde(deserialize_with = "web::null_as_default")]
    properties: Properties,
    #[serde(deserialize_with = "web::null_as_default")]
    geometry: Geometry,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Properties {
    place_id: Option<Box<RawValue>>,
    name: Option<Box<RawValue>>,
    lat: Option<f64>,
    lon: Option<f64>,
    street: Option<Box<RawValue>>,
    city: Option<Box<RawValue>>,
    #[serde(deserialize_with = "web::null_as_default")]
    categories: Vec<Option<String>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Geometry {
    #[serde(deserialize_with = "web::null_as_default")]
    coordinates: Vec<Option<f64>>,
}

fn loose_text(value: Option<&RawValue>) -> String {
    let Some(raw) = value.map(RawValue::get) else {
        return String::new();
    };
    if raw.starts_with('"') {
        return serde_json::from_str(raw).unwrap_or_default();
    }
    if raw.starts_with(|first: char| first == '-' || first.is_ascii_digit()) {
        return raw.to_owned();
    }
    String::new()
}

pub struct GeoapifySource {
    config: GeoapifyConfig,
    client: reqwest::Client,
    pub(super) timeout: Duration,
}

fn unavailable(reason: impl std::fmt::Display) -> Error {
    Error::SourceUnavailable(reason.to_string())
}

impl GeoapifySource {
    pub fn new(config: GeoapifyConfig) -> Self {
        Self {
            config,
            client: reqwest::Client::new(),
            timeout: TIMEOUT,
        }
    }

    async fn find_within(
        &self,
        category: Category,
        origin: Point,
        radius_meters: u32,
    ) -> Result<Vec<Place>, Error> {
        let url = reqwest::Url::parse(&self.places_url(category, origin, radius_meters))
            .map_err(|error| Error::Other(format!("build geoapify request: {error}")))?;
        let mut response = self
            .client
            .get(url)
            .timeout(self.timeout)
            .header(header::ACCEPT, "application/json")
            .header(header::USER_AGENT, &self.config.user_agent)
            .send()
            .await
            .map_err(|error| unavailable(error.without_url()))?;
        if response.status() != reqwest::StatusCode::OK {
            return Err(unavailable(format!(
                "geoapify answered {}",
                response.status().as_u16()
            )));
        }
        let mut received = Vec::new();
        while received.len() < MAX_RESPONSE_BYTES {
            let chunk = response
                .chunk()
                .await
                .map_err(|error| unavailable(error.without_url()))?;
            let Some(chunk) = chunk else {
                break;
            };
            let room = MAX_RESPONSE_BYTES - received.len();
            received.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }
        let mut deserializer = serde_json::Deserializer::from_slice(&received);
        let body = Option::<Body>::deserialize(&mut deserializer)
            .map_err(|error| unavailable(format!("decode geoapify response: {error}")))?
            .unwrap_or_default();
        Ok(body
            .features
            .into_iter()
            .flatten()
            .filter_map(place_from)
            .collect())
    }

    fn places_url(&self, category: Category, origin: Point, radius_meters: u32) -> String {
        let longitude = origin.longitude.to_string();
        let latitude = origin.latitude.to_string();
        let mut params = QueryValues::default();
        params.set("categories", &category.keys.join(","));
        params.set(
            "filter",
            &format!("circle:{longitude},{latitude},{radius_meters}"),
        );
        params.set("bias", &format!("proximity:{longitude},{latitude}"));
        params.set("conditions", "named");
        params.set("limit", &SOURCE_PLACE_LIMIT.to_string());
        params.set("lang", "en");
        params.set("apiKey", &self.config.api_key);
        format!(
            "{}{PLACES_PATH}?{}",
            self.config.base_url.trim_end_matches('/'),
            params.encode()
        )
    }
}

#[async_trait]
impl PlaceSource for GeoapifySource {
    async fn find(&self, category: Category, origin: Point) -> Result<Vec<Place>, Error> {
        if !self.config.configured() {
            return Err(unavailable("no geoapify api key configured"));
        }
        let mut places = Vec::new();
        for radius in SEARCH_RADII_METERS {
            match self.find_within(category, origin, radius).await {
                Ok(found) => places = found,
                Err(_) if !places.is_empty() => return Ok(places),
                Err(error) => return Err(error),
            }
            if places.len() >= ENOUGH_PLACES {
                break;
            }
        }
        Ok(places)
    }
}

fn place_from(feature: Feature) -> Option<Place> {
    let (latitude, longitude) = coordinates_of(&feature)?;
    let properties = feature.properties;
    let id = loose_text(properties.place_id.as_deref());
    let name = loose_text(properties.name.as_deref());
    if id.is_empty() || name.is_empty() {
        return None;
    }
    let categories: Vec<String> = properties.categories.into_iter().flatten().collect();
    let detail = detail_of(
        &categories,
        loose_text(properties.street.as_deref()),
        loose_text(properties.city.as_deref()),
    );
    Some(Place {
        id,
        name,
        detail,
        latitude,
        longitude,
        distance_km: 0.0,
    })
}

fn coordinates_of(feature: &Feature) -> Option<(f64, f64)> {
    if let (Some(latitude), Some(longitude)) = (feature.properties.lat, feature.properties.lon) {
        return Some((latitude, longitude));
    }
    match feature.geometry.coordinates.as_slice() {
        [longitude, latitude, ..] => {
            Some((latitude.unwrap_or_default(), longitude.unwrap_or_default()))
        }
        _ => None,
    }
}

fn detail_of(categories: &[String], street: String, city: String) -> String {
    [kind_of(categories), street, city]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(DETAIL_SEPARATOR)
}

fn kind_of(categories: &[String]) -> String {
    let depth = |category: &str| category.matches(CATEGORY_SEPARATOR).count();
    let deepest = categories.iter().fold("", |deepest, category| {
        if depth(category) > depth(deepest) {
            category
        } else {
            deepest
        }
    });
    deepest
        .rsplit_once(CATEGORY_SEPARATOR)
        .map(|(_, last)| humanize(last))
        .unwrap_or_default()
}

fn humanize(value: &str) -> String {
    let spaced = value.replace('_', " ");
    let mut characters = spaced.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

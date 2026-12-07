mod geoapify;
mod http;
mod service;
mod store;

use async_trait::async_trait;
use serde::{Deserialize, Serialize, Serializer};

pub use geoapify::GeoapifyGeocoder;
pub use http::{resolve, suggest};
pub use service::{DestinationService, config_from_env, edit_distance, normalize};
pub use store::{EmbeddedCatalog, PostgresDestinationStore};

const LARGEST_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

fn degrees<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < LARGEST_EXACT_INTEGER {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    #[default]
    Region,
    NationalPark,
    Mountains,
    Island,
    Lake,
    State,
    County,
    City,
    Neighborhood,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Region => "region",
            Self::NationalPark => "national_park",
            Self::Mountains => "mountains",
            Self::Island => "island",
            Self::Lake => "lake",
            Self::State => "state",
            Self::County => "county",
            Self::City => "city",
            Self::Neighborhood => "neighborhood",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    #[default]
    Catalog,
    State,
    Listings,
    Geocoder,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bounds {
    #[serde(serialize_with = "degrees")]
    pub west: f64,
    #[serde(serialize_with = "degrees")]
    pub south: f64,
    #[serde(serialize_with = "degrees")]
    pub east: f64,
    #[serde(serialize_with = "degrees")]
    pub north: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Point {
    #[serde(rename = "lat", serialize_with = "degrees")]
    pub latitude: f64,
    #[serde(rename = "lon", serialize_with = "degrees")]
    pub longitude: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Destination {
    pub id: String,
    pub name: String,
    pub label: String,
    pub kind: Kind,
    pub source: Source,
    pub center: Point,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Bounds>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<Bounds>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(rename = "corrected_from", skip_serializing_if = "String::is_empty")]
    pub corrected: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Suggestion {
    #[serde(flatten)]
    pub destination: Destination,
    #[serde(rename = "listing_count")]
    pub listings: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct CatalogEntry {
    pub id: String,
    pub name: String,
    pub label: String,
    pub kind: Kind,
    pub aliases: Vec<String>,
    pub bounds: Bounds,
    pub margin_km: f64,
    pub osm: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListingPlace {
    pub city: String,
    pub region: String,
    pub center: Point,
    pub listings: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct GeocodedPlace {
    pub name: String,
    pub label: String,
    pub region: String,
    pub country: String,
    pub result_type: String,
    pub center: Point,
    pub bounds: Option<Bounds>,
}

#[derive(Clone)]
pub struct GeoapifyConfig {
    pub base_url: String,
    pub api_key: String,
    pub user_agent: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("type a place to search")]
    EmptyQuery,
    #[error("we could not find that place")]
    UnknownDestination,
    #[error("place lookup is unavailable: {0}")]
    GeocoderUnavailable(String),
    #[error("parse geocode base url: {0}")]
    GeocoderBaseUrl(url::ParseError),
    #[error("load listing places: {0}")]
    ListingPlaces(#[source] Box<dyn std::error::Error + Send + Sync>),
}

pub const GEOCODER_UNAVAILABLE: &str = "place lookup is unavailable";

pub trait Catalog: Send + Sync {
    fn entries(&self) -> &[CatalogEntry];
}

#[async_trait]
pub trait PlaceLister: Send + Sync {
    async fn listing_places(&self) -> Result<Vec<ListingPlace>, Error>;
}

#[async_trait]
pub trait Geocoder: Send + Sync {
    async fn geocode(&self, text: &str) -> Result<Vec<GeocodedPlace>, Error>;
}

#[async_trait]
pub trait Resolver: Send + Sync {
    async fn resolve(&self, text: &str) -> Result<Destination, Error>;
}

#[async_trait]
pub trait Suggester: Send + Sync {
    async fn suggest(&self, text: &str) -> Result<Vec<Suggestion>, Error>;
}

#[cfg(test)]
mod tests;

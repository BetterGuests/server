mod geoapify;
mod http;
mod service;

use std::time::Duration;

use async_trait::async_trait;
use serde::{Serialize, Serializer};
use uuid::Uuid;

pub use geoapify::GeoapifySource;
pub use http::search;
pub use service::{GeoapifyConfig, NearbyService};

const CACHE_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_CACHED_SEARCHES: usize = 1024;
const MAX_PLACES: usize = 20;
const SOURCE_PLACE_LIMIT: usize = 20;
const ENOUGH_PLACES: usize = 5;
const SEARCH_RADII_METERS: [u32; 3] = [8000, 25000, 60000];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("unknown category")]
    UnknownCategory,
    #[error("nearby places are unavailable: {0}")]
    SourceUnavailable(String),
    #[error("{0}")]
    Other(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Point {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Category {
    pub id: &'static str,
    pub keys: &'static [&'static str],
}

fn number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Place {
    pub id: String,
    pub name: String,
    pub detail: String,
    #[serde(rename = "lat", serialize_with = "number")]
    pub latitude: f64,
    #[serde(rename = "lon", serialize_with = "number")]
    pub longitude: f64,
    #[serde(serialize_with = "number")]
    pub distance_km: f64,
}

#[async_trait]
pub trait LocationReader: Send + Sync {
    async fn location(&self, listing_id: Uuid) -> Result<Point, Error>;
}

#[async_trait]
pub trait PlaceSource: Send + Sync {
    async fn find(&self, category: Category, origin: Point) -> Result<Vec<Place>, Error>;
}

#[async_trait]
pub trait PlaceSearcher: Send + Sync {
    async fn search(&self, listing_id: Uuid, category_id: &str) -> Result<Vec<Place>, Error>;
}

#[cfg(test)]
mod tests;

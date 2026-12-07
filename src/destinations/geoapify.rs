use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::{ACCEPT, USER_AGENT};
use serde::Deserialize;
use url::Url;

use super::{Bounds, Error, GeoapifyConfig, GeocodedPlace, Geocoder, Point};
use crate::web::null_as_default;

const SEARCH_PATH: &str = "/v1/geocode/search";
const GEOAPIFY_HOST: &str = "api.geoapify.com";
const GEOAPIFY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_RESPONSE_BYTES: usize = 1 << 20;
const RESULT_LIMIT: &str = "5";

#[derive(Default, Deserialize)]
#[serde(default)]
struct BoundingBox {
    #[serde(deserialize_with = "null_as_default")]
    lon1: f64,
    #[serde(deserialize_with = "null_as_default")]
    lat1: f64,
    #[serde(deserialize_with = "null_as_default")]
    lon2: f64,
    #[serde(deserialize_with = "null_as_default")]
    lat2: f64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SearchResult {
    #[serde(deserialize_with = "null_as_default")]
    name: String,
    #[serde(deserialize_with = "null_as_default")]
    formatted: String,
    #[serde(deserialize_with = "null_as_default")]
    state: String,
    #[serde(deserialize_with = "null_as_default")]
    country_code: String,
    #[serde(deserialize_with = "null_as_default")]
    result_type: String,
    #[serde(deserialize_with = "null_as_default")]
    lat: f64,
    #[serde(deserialize_with = "null_as_default")]
    lon: f64,
    bbox: Option<BoundingBox>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct SearchResponse {
    #[serde(deserialize_with = "null_as_default")]
    results: Vec<SearchResult>,
}

pub struct GeoapifyGeocoder {
    config: GeoapifyConfig,
    http: reqwest::Client,
}

fn unavailable(detail: impl std::fmt::Display) -> Error {
    Error::GeocoderUnavailable(detail.to_string())
}

pub(super) fn places_from(body: &[u8]) -> Result<Vec<GeocodedPlace>, Error> {
    let response = serde_json::Deserializer::from_slice(body)
        .into_iter::<Option<SearchResponse>>()
        .next()
        .ok_or_else(|| unavailable("decode geocode response: EOF"))?
        .map_err(|error| unavailable(format!("decode geocode response: {error}")))?
        .unwrap_or_default();
    Ok(response
        .results
        .into_iter()
        .map(|result| GeocodedPlace {
            name: result.name,
            label: result.formatted,
            region: result.state,
            country: result.country_code.to_uppercase(),
            result_type: result.result_type,
            center: Point {
                latitude: result.lat,
                longitude: result.lon,
            },
            bounds: result
                .bbox
                .map(|found| Bounds {
                    west: found.lon1.min(found.lon2),
                    east: found.lon1.max(found.lon2),
                    south: found.lat1.min(found.lat2),
                    north: found.lat1.max(found.lat2),
                })
                .filter(Bounds::valid),
        })
        .collect())
}

impl GeoapifyGeocoder {
    pub fn new(config: GeoapifyConfig) -> Self {
        Self::with_client(config, reqwest::Client::new())
    }

    pub fn with_client(config: GeoapifyConfig, http: reqwest::Client) -> Self {
        Self { config, http }
    }

    pub(super) fn search_url(&self, text: &str) -> Result<Url, Error> {
        if self.config.api_key.is_empty() {
            return Err(unavailable("no geoapify api key configured"));
        }
        let address = format!(
            "{}{SEARCH_PATH}",
            self.config.base_url.trim_end_matches('/')
        );
        let mut url = Url::parse(&address).map_err(Error::GeocoderBaseUrl)?;
        if url.scheme() != "https" || url.host_str() != Some(GEOAPIFY_HOST) {
            return Err(unavailable(format!("geocoder host is not {GEOAPIFY_HOST}")));
        }
        url.set_query(None);
        url.query_pairs_mut()
            .append_pair("apiKey", &self.config.api_key)
            .append_pair("filter", "countrycode:us")
            .append_pair("format", "json")
            .append_pair("lang", "en")
            .append_pair("limit", RESULT_LIMIT)
            .append_pair("text", text);
        Ok(url)
    }
}

#[async_trait]
impl Geocoder for GeoapifyGeocoder {
    async fn geocode(&self, text: &str) -> Result<Vec<GeocodedPlace>, Error> {
        let url = self.search_url(text)?;
        let transport = |error: reqwest::Error| unavailable(error.without_url());
        let mut response = self
            .http
            .get(url)
            .timeout(GEOAPIFY_TIMEOUT)
            .header(ACCEPT, "application/json")
            .header(USER_AGENT, &self.config.user_agent)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(unavailable(format!("geoapify answered {status}")));
        }
        let mut body = Vec::new();
        while body.len() < MAX_RESPONSE_BYTES {
            let Some(chunk) = response.chunk().await.map_err(transport)? else {
                break;
            };
            body.extend_from_slice(&chunk);
        }
        body.truncate(MAX_RESPONSE_BYTES);
        places_from(&body)
    }
}

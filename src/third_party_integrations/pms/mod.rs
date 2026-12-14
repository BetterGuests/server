mod client;
mod countries;
mod download;
mod guesty;
mod hospitable;
mod hostaway;
mod http;
mod lodgify;
mod markup;
mod ownerrez;
mod property_types;
mod service;
mod signin;
mod store;
mod text;

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize, Serializer};
use tokio::time::Instant;
use uuid::Uuid;

use crate::listings::{
    self, Address, BoxError, CreateListingInput, Listing, ListingType, PropertyType, Setup,
};
use crate::web;

pub use download::{PhotoError, WebPhotoFetcher};
pub use guesty::GuestySource;
pub use hospitable::HospitableSource;
pub use hostaway::HostawaySource;
pub use http::{
    PmsApi, authorize, connect, connections, disconnect, import_properties, preview, providers,
};
pub use lodgify::LodgifySource;
pub use ownerrez::OwnerRezSource;
pub use service::ImportService;
pub use signin::{App, ConfigError, SignInService, apps_from_lookup};
pub use store::PostgresConnectionStore;

pub const PHOTO_DOWNLOAD_DEADLINE: Duration = Duration::from_secs(30);

const MAX_PROPERTIES: usize = 100;
const MAX_PROPERTIES_PER_BATCH: usize = 25;
const MAX_HOST_LISTINGS: usize = 100;
const MAX_PHOTOS_PER_LISTING: usize = 20;
const MAX_PHOTO_BYTES: usize = 7 * 1024 * 1024;
const MAX_CREDENTIAL_LENGTH: usize = 4096;
const MINIMUM_BOOKING_AGE: i64 = 18;
const PLATFORM_CURRENCY: &str = "USD";
const PARALLEL_PHOTO_JOBS: usize = 2;
const PHOTO_JOB_DEADLINE: Duration = Duration::from_secs(15 * 60);
const PROVIDER_DEADLINE: Duration = Duration::from_secs(25);

const MISSING_PROPERTY_TYPE: &str = "the property type";
const MISSING_BEDS: &str = "the bed count";
const MISSING_BATHROOMS: &str = "the bathroom count";

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProviderName(Cow<'static, str>);

impl ProviderName {
    pub const LODGIFY: Self = Self(Cow::Borrowed("lodgify"));
    pub const GUESTY: Self = Self(Cow::Borrowed("guesty"));
    pub const HOSTAWAY: Self = Self(Cow::Borrowed("hostaway"));
    pub const HOSPITABLE: Self = Self(Cow::Borrowed("hospitable"));
    pub const OWNERREZ: Self = Self(Cow::Borrowed("ownerrez"));

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for ProviderName {
    fn from(value: &str) -> Self {
        Self(Cow::Owned(value.to_owned()))
    }
}

impl std::fmt::Display for ProviderName {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("that property system is not supported")]
    UnknownProvider,
    #[error("fill in every field to connect")]
    CredentialsRequired,
    #[error("that system refused those details, check them and try again")]
    CredentialsRefused,
    #[error("that system is asking us to slow down, try again in a few minutes")]
    ProviderBusy,
    #[error("we could not read from that system, try again{0}")]
    ProviderFailed(String),
    #[error("choose at least one place to import")]
    NothingSelected,
    #[error("import up to 25 places at a time")]
    TooManySelected,
    #[error("that sign in ran out, connect again")]
    SignInExpired,
    #[error("{0}: {1}")]
    Context(String, #[source] Box<Error>),
    #[error("{0}")]
    Other(#[source] BoxError),
}

impl Error {
    pub fn kind(&self) -> &Error {
        match self {
            Self::Context(_, inner) => inner.kind(),
            other => other,
        }
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Credentials {
    pub account: String,
    pub secret: String,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Credentials([redacted])")
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Property {
    pub id: String,
    pub title: String,
    pub description: String,
    pub address: Address,
    pub listing_type: ListingType,
    pub property_type: PropertyType,
    pub max_guests: i64,
    pub bedrooms: i64,
    pub beds: i64,
    pub bathrooms: f64,
    pub nightly_cents: i64,
    pub currency: String,
    pub photo_urls: Vec<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    #[default]
    Ready,
    AlreadyAdded,
    NeedsDetails,
    Imported,
    Failed,
}

fn whole_or_fraction<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Draft {
    pub title: String,
    pub description: String,
    pub address: Address,
    #[serde(rename = "type")]
    pub listing_type: ListingType,
    pub property_type: PropertyType,
    pub max_guests: i64,
    pub bedrooms: i64,
    pub beds: i64,
    #[serde(serialize_with = "whole_or_fraction")]
    pub bathrooms: f64,
}

impl Draft {
    fn is_encodable(&self) -> bool {
        [
            self.bathrooms,
            self.address.latitude,
            self.address.longitude,
        ]
        .iter()
        .all(|value| value.is_finite())
    }
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Candidate {
    pub id: String,
    pub askable: bool,
    pub state: State,
    pub missing: Vec<&'static str>,
    pub photo_count: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub cover_url: String,
    #[serde(skip_serializing_if = "is_zero")]
    pub nightly_cents: i64,
    pub draft: Draft,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Outcome {
    pub id: String,
    pub title: String,
    pub city: String,
    pub state: State,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listing_id: Option<Uuid>,
    pub photos_queued: usize,
    pub price_set: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Answer {
    #[serde(deserialize_with = "web::null_as_default")]
    pub property_type: PropertyType,
    #[serde(deserialize_with = "web::null_as_default")]
    pub beds: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub bathrooms: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Selection {
    pub property_ids: Vec<String>,
    pub answers: HashMap<String, Answer>,
}

#[async_trait]
pub trait Source: Send + Sync {
    async fn properties(
        &self,
        credentials: &Credentials,
        deadline: Instant,
    ) -> Result<Vec<Property>, Error>;
}

#[async_trait]
pub trait Authorizer: Send + Sync {
    fn authorize_url(&self, state: &str) -> String;
    async fn exchange(&self, code: &str, deadline: Instant) -> Result<String, Error>;
}

pub trait PassOpener: Send + Sync {
    fn handles(&self, provider: &ProviderName) -> bool;
    fn token(&self, host_id: Uuid, provider: &ProviderName, pass: &str) -> Result<String, Error>;
}

#[async_trait]
pub trait SignIns: Send + Sync {
    fn providers(&self) -> Vec<ProviderName>;
    fn start(&self, host_id: Uuid, provider: &ProviderName) -> Result<String, Error>;
    async fn finish(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        code: &str,
        state: &str,
    ) -> Result<String, Error>;
}

#[async_trait]
pub trait ConnectionRecorder: Send + Sync {
    async fn record(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error>;

    async fn imported(&self, _host_id: Uuid, _provider: &ProviderName) -> Result<(), Error> {
        Ok(())
    }
}

/// A property system a host has read places from. Better Guests keeps no
/// credentials, so this is only a record of the link, not a live session.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Connection {
    pub provider: String,
    pub connected_at: chrono::DateTime<chrono::Utc>,
    pub last_imported_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[async_trait]
pub trait ConnectionBook: Send + Sync {
    async fn list(&self, host_id: Uuid) -> Result<Vec<Connection>, Error>;
    /// Forgets the link only. Listings imported from the system are kept.
    async fn forget(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error>;
}

#[async_trait]
pub trait DraftWriter: Send + Sync {
    async fn create_listing(
        &self,
        host_id: Uuid,
        input: CreateListingInput,
    ) -> Result<Listing, listings::Error>;
    async fn set_price(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nightly_cents: i64,
    ) -> Result<Setup, listings::Error>;
    async fn import_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        data: Vec<u8>,
    ) -> Result<(), listings::Error>;
}

#[async_trait]
pub trait PhotoFetcher: Send + Sync {
    async fn fetch(&self, address: &str) -> Result<(Vec<u8>, String), BoxError>;
}

#[async_trait]
pub trait Importer: Send + Sync {
    async fn preview(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
    ) -> Result<Vec<Candidate>, Error>;
    async fn import(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
        selection: &Selection,
    ) -> Result<Vec<Outcome>, Error>;
}

#[cfg(test)]
mod tests;

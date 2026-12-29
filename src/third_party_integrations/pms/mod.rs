pub(super) mod client;
mod countries;
mod download;
mod guesty;
mod hospitable;
mod hospitable_airbnb;
mod hospitable_bookings;
mod hospitable_calendar;
mod hospitable_messages;
mod hostaway;
mod http;
mod lodgify;
mod markup;
mod personal_tokens;
mod property_types;
mod service;
mod signin;
mod store;
mod sync;
mod text;

use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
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
pub use hospitable_airbnb::AirbnbRate;
pub use hospitable_bookings::{HospitableBookings, SiteReservation, SiteReservationStatus};
pub use hospitable_calendar::{CalendarDay, NightState, check_stay, nightly_prices};
pub use hospitable_messages::SiteMessage;
pub use hostaway::HostawaySource;
pub use http::{
    PmsApi, authorize, connect, connections, disconnect, forget_token, import_properties,
    photo_progress, preview, providers, sync_places, sync_preview,
};
pub use lodgify::LodgifySource;
pub(crate) use markup::plain_text;
pub use personal_tokens::{EitherTokens, PersonalTokens, TokenVault, WeakKey};
pub use service::ImportService;
pub use signin::{App, ConfigError, SignInService, apps_from_lookup};
pub use store::PostgresConnectionStore;
pub use sync::{
    Incoming, ListingRefresher, Pair, SyncListing, SyncOutcome, SyncPlace, SyncPreview, Syncer,
};

pub const PHOTO_DOWNLOAD_DEADLINE: Duration = Duration::from_secs(30);

const MAX_PROPERTIES: usize = 100;
const MAX_PROPERTIES_PER_BATCH: usize = 25;
const MAX_HOST_LISTINGS: usize = 100;
const MAX_PHOTOS_PER_LISTING: usize = listings::MAX_PHOTOS;
const MAX_PHOTO_BYTES: usize = 7 * 1024 * 1024;
const MAX_CREDENTIAL_LENGTH: usize = 4096;
const MINIMUM_BOOKING_AGE: i64 = 18;
const PLATFORM_CURRENCY: &str = "USD";
const PARALLEL_PHOTO_JOBS: usize = 2;
const PHOTO_JOB_DEADLINE: Duration = Duration::from_secs(15 * 60);
const PHOTO_RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(5)];
const PHOTO_PROGRESS_KEPT: Duration = Duration::from_secs(60 * 60);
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
    pub const WITH_CHECKOUT_PAGE: [Self; 1] = [Self::HOSPITABLE];

    pub fn gives_checkout_page(&self) -> bool {
        Self::WITH_CHECKOUT_PAGE.contains(self)
    }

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StayRule {
    TooShort(Option<i64>),
    TooLong,
    NoArrivals,
    NoDepartures,
    ShortNotice,
    NotOpenYet,
    Closed,
    PartyRefused,
    DatesRefused,
}

impl StayRule {
    pub fn code(self) -> &'static str {
        match self {
            Self::TooShort(_) => "stay_too_short",
            Self::TooLong => "stay_too_long",
            Self::NoArrivals => "no_check_in",
            Self::NoDepartures => "no_check_out",
            Self::ShortNotice => "short_notice",
            Self::NotOpenYet => "not_open_yet",
            Self::Closed => "dates_closed",
            Self::PartyRefused => "party_refused",
            Self::DatesRefused => "dates_refused",
        }
    }
}

impl std::fmt::Display for StayRule {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self {
            Self::TooShort(Some(nights)) => {
                let unit = if *nights == 1 { "night" } else { "nights" };
                return write!(
                    formatter,
                    "a stay from that day needs at least {nights} {unit}"
                );
            }
            Self::TooShort(None) => "that stay is too short for this place",
            Self::TooLong => "that stay is too long for this place",
            Self::NoArrivals => "guests cannot check in on that day",
            Self::NoDepartures => "guests cannot check out on that day",
            Self::ShortNotice => "the host needs more notice before a stay",
            Self::NotOpenYet => "the host has not opened those dates yet",
            Self::Closed => "the host has closed those dates",
            Self::PartyRefused => "this place does not take that many guests or pets",
            Self::DatesRefused => "the host does not allow those dates",
        };
        formatter.write_str(reason)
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
    #[error("match each place to one listing")]
    PairedTwice,
    #[error("that sign in ran out, connect again")]
    SignInExpired,
    #[error("those dates are no longer available")]
    DatesUnavailable,
    #[error("{0}")]
    AgainstRule(StayRule),
    #[error("this place cannot take direct bookings right now")]
    DirectBookingRefused,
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

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Grant {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

impl std::fmt::Debug for Grant {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Grant([redacted])")
    }
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct SealedTokens {
    pub sealed: String,
    pub access_expires_at: Option<DateTime<Utc>>,
}

impl std::fmt::Debug for SealedTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SealedTokens")
            .field("sealed", &"[redacted]")
            .field("access_expires_at", &self.access_expires_at)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptTokens {
    pub tokens: SealedTokens,
    pub generation: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Link {
    pub listing_id: Uuid,
    pub property_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkedProperty {
    pub host_id: Uuid,
    pub provider: ProviderName,
    pub property_id: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Guests {
    pub adults: i64,
    pub children: i64,
    pub infants: i64,
    pub pets: i64,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct GuestDetails {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub first_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub email: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub phone: String,
}

impl std::fmt::Debug for GuestDetails {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("GuestDetails([redacted])")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuoteRequest {
    pub property_id: String,
    pub checkin: NaiveDate,
    pub checkout: NaiveDate,
    pub guests: Guests,
    pub guest: GuestDetails,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Charge {
    pub label: String,
    pub amount_cents: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StayQuote {
    pub quote_id: String,
    pub booking_url: String,
    pub currency: String,
    pub stay_cents: i64,
    pub fees: Vec<Charge>,
    pub discounts: Vec<Charge>,
    pub taxes: Vec<Charge>,
    pub total_cents: i64,
}

pub fn is_cleaning(label: &str) -> bool {
    let label = label.to_lowercase();
    ["clean", "housekeep"]
        .iter()
        .any(|word| label.contains(word))
}

impl StayQuote {
    pub fn cleaning_cents(&self) -> Option<i64> {
        self.currency.eq_ignore_ascii_case("usd").then(|| {
            self.fees
                .iter()
                .filter(|fee| is_cleaning(&fee.label))
                .map(|fee| fee.amount_cents)
                .sum::<i64>()
                .max(0)
        })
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PhotoProgress {
    pub listing_id: Uuid,
    pub total: usize,
    pub saved: usize,
    pub done: bool,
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
    async fn exchange(&self, code: &str, deadline: Instant) -> Result<Grant, Error>;
    async fn refresh(&self, _refresh_token: &str, _deadline: Instant) -> Result<Grant, Error> {
        Err(Error::SignInExpired)
    }
}

#[async_trait]
pub trait SignInVault: Send + Sync {
    async fn keep(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        tokens: &SealedTokens,
    ) -> Result<(), Error>;
    async fn kept(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Result<Option<KeptTokens>, Error>;
    async fn replace(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        generation: i64,
        tokens: &SealedTokens,
    ) -> Result<bool, Error>;
    async fn forget(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        generation: i64,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait HostTokens: Send + Sync {
    async fn access_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        deadline: Instant,
    ) -> Result<String, Error>;
    async fn renew(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        refused_token: &str,
        deadline: Instant,
    ) -> Result<String, Error>;
}

#[async_trait]
pub trait Quoter: Send + Sync {
    async fn quote(
        &self,
        access_token: &str,
        request: &QuoteRequest,
        deadline: Instant,
    ) -> Result<StayQuote, Error>;
}

#[async_trait]
pub trait PropertyLinks: Send + Sync {
    async fn link(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        links: &[Link],
    ) -> Result<(), Error>;
    async fn relink(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        links: &[Link],
    ) -> Result<(), Error>;
    async fn linked(&self, host_id: Uuid, provider: &ProviderName) -> Result<Vec<Link>, Error>;
    async fn property_for(&self, listing_id: Uuid) -> Result<Option<LinkedProperty>, Error>;
    async fn awaits_calendar(&self, _listing_id: Uuid) -> Result<bool, Error> {
        Ok(false)
    }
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Connection {
    pub provider: String,
    pub connected_at: chrono::DateTime<chrono::Utc>,
    pub last_imported_at: Option<chrono::DateTime<chrono::Utc>>,
}

#[async_trait]
pub trait ConnectionBook: Send + Sync {
    async fn list(&self, host_id: Uuid) -> Result<Vec<Connection>, Error>;
    async fn disconnect(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error>;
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
    async fn publish(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), listings::Error>;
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
    fn photo_progress(&self, host_id: Uuid) -> Vec<PhotoProgress>;
}

#[cfg(test)]
mod tests;

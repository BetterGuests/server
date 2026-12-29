mod booking_link;
mod host_calendar;
mod http;
mod service;
mod stay_link;
mod store;

use async_trait::async_trait;
use chrono::NaiveDate;
use serde::Serialize;
use uuid::Uuid;

use crate::bookings::{self, BookingService};
use crate::stays;
use crate::third_party_integrations::pms::{self, AirbnbRate, GuestDetails, Guests, StayRule};

pub use booking_link::BookingLinkService;
pub use host_calendar::{HostCalendars, HostRulesService, NightWord};
pub use http::{checkout_quote, open_booking_link, stay_rules};
pub use service::CheckoutService;
pub use stay_link::fills_dates;
pub use store::PostgresCheckoutStore;

pub const MAX_GUESTS_OF_ONE_KIND: i64 = 50;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stay {
    pub listing_id: Uuid,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub guests: Guests,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    PriceView,
    Reserve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LineKind {
    Stay,
    Fee,
    Discount,
    Tax,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    pub kind: LineKind,
    pub label: String,
    pub amount_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NightPrice {
    pub date: NaiveDate,
    pub amount_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StayDay {
    pub date: NaiveDate,
    pub night: NightWord,
    pub minimum_nights: i64,
    pub arrivals: bool,
    pub departures: bool,
    pub price_cents: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct StayRules {
    pub connected: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub awaits_calendar: bool,
    pub currency: String,
    pub days: Vec<StayDay>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub airbnb: Option<AirbnbRate>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckoutQuote {
    pub quote_id: String,
    pub booking_url: String,
    pub currency: String,
    pub lines: Vec<Line>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nights: Vec<NightPrice>,
    pub total_cents: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BookingPage {
    pub booking_url: String,
    pub fills_dates: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutListing {
    pub host_id: Uuid,
    pub time_zone: String,
    pub open_for_booking: bool,
    pub awaits_calendar: bool,
    pub booking_url: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}")]
    InvalidStay(String),
    #[error("listing not found")]
    ListingNotFound,
    #[error(transparent)]
    Screening(bookings::Error),
    #[error("this is your own place, so block the dates instead of booking them")]
    OwnListing,
    #[error("this listing is not taking bookings right now")]
    ListingPaused,
    #[error("this place cannot be booked until its calendar is connected")]
    CalendarNotConnected,
    #[error("those dates are no longer available")]
    DatesUnavailable,
    #[error("{0}")]
    AgainstRule(StayRule),
    #[error("this place cannot take direct bookings right now")]
    DirectBookingUnavailable(#[source] pms::Error),
    #[error("this place has no booking link yet")]
    BookingLinkMissing,
    #[error("the booking system is busy, try again in a few minutes")]
    ProviderBusy,
    #[error("we could not get the price, try again: {0}")]
    ProviderFailed(#[source] pms::Error),
    #[error(transparent)]
    TimeZone(#[from] stays::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error("{0}")]
    Other(#[source] pms::Error),
}

#[async_trait]
pub trait Listings: Send + Sync {
    async fn listing(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<CheckoutListing>, Error>;
    async fn dates_taken(
        &self,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<bool, Error>;
    async fn record_visit(
        &self,
        guest_id: Uuid,
        stay: &Stay,
        quoted_cleaning_cents: Option<i64>,
        sent_email: Option<&str>,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait GuestScreening: Send + Sync {
    async fn screen(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<(), bookings::Error>;
}

#[async_trait]
impl GuestScreening for BookingService {
    async fn screen(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<(), bookings::Error> {
        self.screen_guest(guest_id, listing_id, starts_on, ends_on)
            .await
            .map(|_| ())
    }
}

#[async_trait]
pub trait GuestContacts: Send + Sync {
    async fn contact(&self, account_id: Uuid) -> anyhow::Result<GuestDetails>;
}

#[async_trait]
pub trait BookingEmails: Send + Sync {
    async fn address_for(
        &self,
        guest_id: Uuid,
        host_id: Uuid,
        stay: &Stay,
        own_email: &str,
    ) -> Option<String>;
}

#[async_trait]
pub trait Quotes: Send + Sync {
    async fn quote(
        &self,
        guest_id: Uuid,
        stay: Stay,
        purpose: Purpose,
    ) -> Result<CheckoutQuote, Error>;
}

#[async_trait]
pub trait BookingLinks: Send + Sync {
    async fn open(&self, guest_id: Uuid, stay: Stay) -> Result<BookingPage, Error>;
}

#[async_trait]
pub trait HostRules: Send + Sync {
    async fn rules(&self, listing_id: Uuid) -> Result<StayRules, Error>;
}

#[cfg(test)]
mod tests;

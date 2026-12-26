mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Serialize, Serializer};
use uuid::Uuid;

use crate::guest_tier::{self, GuestTierService};
use crate::host_discounts::HostDiscountService;
use crate::realtime::RealtimeService;
use crate::{contact_info, stays, web};

pub use crate::auth::BanChecker;
pub use crate::guest_tier::VerificationChecker;
pub use http::{
    APP_UPDATE_NEEDED_CODE, BookingApi, BookingCreator, BookingReader, BookingResponder,
    approve_booking, cancel_booking, continue_checkout, create_booking, create_failure,
    decline_booking, get_booking, list_host_bookings, list_host_requests, list_my_bookings,
};
pub use service::BookingService;
pub use store::PostgresBookingStore;

pub const BOOKING_EVENT_KIND: &str = "booking";
pub const MAX_DECLINE_REASON_LENGTH: usize = 500;
pub const MAX_DAYS_AHEAD: u64 = 365;
pub const MAX_OPEN_REQUESTS: i64 = 5;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    AwaitingPayment,
    #[default]
    Requested,
    Declined,
    Pending,
    Confirmed,
    Cancelled,
    Completed,
}

impl Status {
    const ALL: [Status; 7] = [
        Status::AwaitingPayment,
        Status::Requested,
        Status::Declined,
        Status::Pending,
        Status::Confirmed,
        Status::Cancelled,
        Status::Completed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Status::AwaitingPayment => "awaiting_payment",
            Status::Requested => "requested",
            Status::Declined => "declined",
            Status::Pending => "pending",
            Status::Confirmed => "confirmed",
            Status::Cancelled => "cancelled",
            Status::Completed => "completed",
        }
    }

    pub fn parse(value: &str) -> Option<Status> {
        Status::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Guest,
    Host,
}

fn midnight_utc<S: Serializer>(date: &NaiveDate, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.collect_str(&format_args!("{}T00:00:00Z", date.format("%Y-%m-%d")))
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Booking {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub guest_id: Uuid,
    pub status: Status,
    #[serde(serialize_with = "midnight_utc")]
    pub starts_on: NaiveDate,
    #[serde(serialize_with = "midnight_utc")]
    pub ends_on: NaiveDate,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub completed_at: Option<DateTime<Utc>>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub decided_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification_id: Option<Uuid>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub verification_level: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(skip)]
    pub expected_total_cents: Option<i64>,
    pub discount_percent: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pays_here: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub requested_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub checkout_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentState {
    FinishPaying,
    CardHeld,
    Charging,
    Paid,
    Failed,
    ReleasingHold,
    HoldReleased,
    NotFinished,
    RefundDue,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Detail {
    #[serde(flatten)]
    pub booking: Booking,
    pub host_id: Uuid,
    pub role: Role,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub guest_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub guest_avatar_url: String,
    pub guest_verified: bool,
    pub listing_title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub listing_city: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub listing_region: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host_avatar_url: String,
    pub nights: i64,
    pub nightly_price_cents: i64,
    pub stay_cents: i64,
    pub discount_cents: i64,
    pub stay_before_discount_cents: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub guest_tier: String,
    pub total_cents: i64,
    pub currency: String,
    #[serde(skip)]
    pub listing_paused: bool,
    #[serde(skip)]
    pub listing_time_zone: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub decline_reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub payment: Option<PaymentState>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BookingEvent {
    pub booking_id: Uuid,
    pub status: Status,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListingRules {
    pub time_zone: String,
    pub minimum_nights: i64,
    pub open_requests: i64,
    pub host_billing_hold: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Admission {
    pub level: String,
    pub verification_id: Option<Uuid>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CreateBookingInput {
    pub listing_id: Uuid,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub expected_total_cents: Option<i64>,
    pub can_take_payment: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid booking{}", suffix(.0))]
    InvalidBooking(String),
    #[error("listing is already booked for part of that date range")]
    BookingOverlaps,
    #[error("a current ID verification is required to book")]
    VerificationRequired,
    #[error("verify your ID again to approve bookings")]
    HostIdRequired,
    #[error("booking not found")]
    BookingNotFound,
    #[error("booking is not awaiting approval")]
    NotAwaitingApproval,
    #[error("a decline reason must be 500 characters or fewer")]
    DeclineReasonTooLong,
    #[error("{}", contact_info::NOTICE)]
    DeclineReasonContact,
    #[error("booking can no longer be cancelled")]
    NotCancellable,
    #[error("this is your own place, so block the dates instead of booking them")]
    OwnListing,
    #[error("the check-in date has passed, so this booking can no longer be approved")]
    StayAlreadyStarted,
    #[error("this guest is suspended, so the booking cannot be approved")]
    GuestBanned,
    #[error("add a working card in billing before approving bookings")]
    HostBillingRequired,
    #[error("this listing is not taking bookings right now")]
    ListingPaused,
    #[error("you already have a trip on these dates")]
    TripOverlaps,
    #[error("you already have a trip on these dates")]
    TripOverlap(Box<Detail>),
    #[error("this place needs a longer stay: at least {0} nights")]
    StayTooShort(i64),
    #[error("wait for hosts to answer your other requests before making another")]
    TooManyOpenRequests,
    #[error(
        "we couldn't approve this booking automatically; contact support and a person will review it"
    )]
    BookingRefused,
    #[error("finish verifying your account before booking: {}", .0.join(", "))]
    StepsRequired(Vec<String>),
    #[error("the price changed, check the new total")]
    PriceChanged { total_cents: i64 },
    #[error("Update the app to book this place")]
    AppUpdateNeeded,
    #[error("Book this place on the host's checkout page, from betterguests.com")]
    HostCheckoutOnly,
    #[error("we could not open the payment page, try again")]
    CheckoutUnavailable,
    #[error("this payment page has closed, so book the stay again")]
    CheckoutEnded,
    #[error("Payments are paused. Try again later.")]
    PaymentsPaused,
    #[error("the payment did not go through, so this booking is off")]
    PaymentFailed,
    #[error(
        "those dates were just booked somewhere else, so this request is closed and the guest was not charged"
    )]
    DatesTaken,
    #[error(
        "your booking system did not confirm the dates, so nothing is approved and the guest was not charged; try again in a few minutes"
    )]
    BookingSystemUnavailable,
    #[error("context deadline exceeded")]
    ApprovalTimedOut,
    #[error(transparent)]
    TimeZone(#[from] stays::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error("{0}: {1}")]
    Check(&'static str, #[source] anyhow::Error),
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

fn suffix(detail: &str) -> String {
    if detail.is_empty() {
        String::new()
    } else {
        format!(": {detail}")
    }
}

#[async_trait]
pub trait BookingStore: Send + Sync {
    async fn listing_rules(
        &self,
        acting_user_id: Uuid,
        listing_id: Uuid,
        arrival: NaiveDate,
    ) -> Result<ListingRules, Error>;
    async fn create(&self, acting_user_id: Uuid, booking: &Booking) -> Result<(), Error>;
}

#[async_trait]
pub trait DetailStore: Send + Sync {
    async fn get(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Detail, Error>;
    async fn list_for_guest(&self, guest_id: Uuid) -> Result<Vec<Detail>, Error>;
    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error>;
    async fn list_requests_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error>;
    async fn decide(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        next: Status,
        reason: &str,
        decided_at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn cancel_by_guest(&self, guest_id: Uuid, booking_id: Uuid) -> Result<(), Error>;
    async fn list_overlapping(
        &self,
        guest_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<Vec<Detail>, Error>;
}

pub trait Publisher: Send + Sync {
    fn publish(&self, user_id: Uuid, kind: &str, event: &BookingEvent);
}

impl Publisher for RealtimeService {
    fn publish(&self, user_id: Uuid, kind: &str, event: &BookingEvent) {
        RealtimeService::publish(self, user_id, kind, event);
    }
}

#[async_trait]
pub trait GuestDiscounts: Send + Sync {
    async fn percent_for(&self, guest_id: Uuid, listing_id: Uuid) -> anyhow::Result<i64>;
}

#[async_trait]
impl GuestDiscounts for HostDiscountService {
    async fn percent_for(&self, guest_id: Uuid, listing_id: Uuid) -> anyhow::Result<i64> {
        Ok(HostDiscountService::percent_for(self, guest_id, listing_id).await?)
    }
}

#[async_trait]
pub trait GuestTierResolver: Send + Sync {
    async fn tier_of(&self, guest_id: Uuid) -> anyhow::Result<guest_tier::Tier>;
}

#[async_trait]
impl GuestTierResolver for GuestTierService {
    async fn tier_of(&self, guest_id: Uuid) -> anyhow::Result<guest_tier::Tier> {
        Ok(GuestTierService::tier_of(self, guest_id).await?)
    }
}

#[async_trait]
pub trait GuestGate: Send + Sync {
    async fn admit(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<Admission, Error>;
}

#[async_trait]
pub trait LinkChecker: Send + Sync {
    async fn linked_to_ban(&self, account_id: Uuid) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait CalendarSyncer: Send + Sync {
    async fn sync_listing(&self, host_id: Uuid, listing_id: Uuid) -> anyhow::Result<()>;
}

#[async_trait]
pub trait HostFees: Send + Sync {
    async fn charge(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        base_cents: i64,
        currency: &str,
    ) -> anyhow::Result<()>;
    async fn ready(&self, host_id: Uuid) -> anyhow::Result<bool>;
}

#[async_trait]
pub trait GuestPayments: Send + Sync {
    async fn takes_payment(&self, listing_id: Uuid) -> anyhow::Result<bool>;
    async fn can_charge(&self, listing_id: Uuid) -> anyhow::Result<bool>;
    async fn open_checkout(&self, guest_id: Uuid, booking_id: Uuid) -> anyhow::Result<String>;
    async fn continue_checkout(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<Option<String>>;
    async fn end_checkout(&self, booking_id: Uuid) -> anyhow::Result<()>;
    async fn charge_or_release(&self, booking_id: Uuid);
    async fn look_again(&self, guest_id: Uuid, booking_id: Uuid);
    fn release_soon(&self, booking_id: Uuid);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reserved {
    NotLinked,
    Held,
    DatesTaken,
}

#[async_trait]
pub trait BookingSystem: Send + Sync {
    async fn reserve(&self, detail: &Detail) -> Result<Reserved, Error>;
    fn take_back_soon(&self, booking_ids: Vec<Uuid>);
}

#[cfg(test)]
mod tests;

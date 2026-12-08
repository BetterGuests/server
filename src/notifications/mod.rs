mod adapters;
mod http;
mod render;
mod service;
mod store;

use std::borrow::Cow;
use std::fmt;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::BoxError;
use crate::realtime::RealtimeService;
use crate::web;

pub use crate::email::Message as Email;
pub use adapters::{AccountEmails, NudgingPublisher};
pub use http::{
    NotificationApi, email_preferences, list_notifications, mark_all_notifications_read,
    mark_notification_read, record_interest, save_email_preferences, unsubscribe, unsubscribe_page,
};
pub use service::{EmailPreferenceService, JourneyService, MailService, NotificationService};
pub use store::PostgresNotificationStore;

pub const NOTIFICATION_EVENT_KIND: &str = "notification";

const CHECK_OUT_REMINDER_LEAD: TimeDelta = TimeDelta::hours(18);
const JOURNEY_PAGE_SIZE: i32 = 200;
const MAX_LISTED: i64 = 50;
const EMAIL_BATCH_SIZE: i32 = 50;
const PICKS_BATCH_SIZE: i32 = 20;
const MAX_PLACE_BYTES: usize = 120;
const MAX_INTERESTS: i64 = 40;
const CATEGORY_REMINDERS: &str = "reminders";
const CATEGORY_MESSAGES: &str = "messages";
const CATEGORY_PICKS: &str = "picks";
const INTEREST_SEARCH: &str = "search";
const INTEREST_VIEW: &str = "view";
const UNSUBSCRIBE_PATH: &str = "/api/v1/email/unsubscribe";
const STATUS_REQUESTED: &str = "requested";
const STATUS_CONFIRMED: &str = "confirmed";
const MISSING_GUEST_NAME: &str = "Your guest";
const DAY_FORMAT: &str = "%b %-d";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    Guest,
    Host,
    Team,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct Kind(Cow<'static, str>);

impl Kind {
    pub const BOOKING_REQUESTED: Self = Self::fixed("booking_requested");
    pub const BOOKING_CONFIRMED: Self = Self::fixed("booking_confirmed");
    pub const BOOKING_DECLINED: Self = Self::fixed("booking_declined");
    pub const BOOKING_CANCELLED: Self = Self::fixed("booking_cancelled");
    pub const ARRIVAL_GUIDE_NEEDED: Self = Self::fixed("arrival_guide_needed");
    pub const ARRIVAL_READY: Self = Self::fixed("arrival_ready");
    pub const CHECK_IN_OPEN: Self = Self::fixed("check_in_open");
    pub const GUEST_CHECKED_IN: Self = Self::fixed("guest_checked_in");
    pub const CHECK_OUT_REMINDER: Self = Self::fixed("check_out_reminder");
    pub const GUEST_CHECKED_OUT: Self = Self::fixed("guest_checked_out");
    pub const REVIEW_INVITE: Self = Self::fixed("review_invite");
    pub const REVIEW_PUBLISHED: Self = Self::fixed("review_published");
    pub const BOOKING_EXPIRED: Self = Self::fixed("booking_expired");
    pub const PROBLEM_REPORTED: Self = Self::fixed("problem_reported");
    pub const PROBLEM_RESOLVED: Self = Self::fixed("problem_resolved");

    const fn fixed(name: &'static str) -> Self {
        Self(Cow::Borrowed(name))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<String> for Kind {
    fn from(name: String) -> Self {
        Self(Cow::Owned(name))
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("notification not found")]
    NotificationNotFound,
    #[error("send one searched place or one viewed stay")]
    InvalidInterest,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error("{0}: {1}")]
    Context(String, #[source] BoxError),
    #[error("{}", lines(.0))]
    Joined(Vec<Error>),
    #[error(transparent)]
    Other(BoxError),
}

fn lines(failures: &[Error]) -> String {
    failures
        .iter()
        .map(Error::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

impl Error {
    fn context(prefix: impl Into<String>, source: impl Into<BoxError>) -> Self {
        Self::Context(prefix.into(), source.into())
    }

    fn join(failures: Vec<Error>) -> Result<(), Error> {
        if failures.is_empty() {
            Ok(())
        } else {
            Err(Self::Joined(failures))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notification {
    pub id: Uuid,
    pub booking_id: Uuid,
    pub role: Role,
    pub kind: Kind,
    pub title: String,
    pub body: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub read_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Inbox {
    pub notifications: Vec<Notification>,
    pub unread_count: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Journey {
    pub booking_id: Uuid,
    pub listing_title: String,
    pub status: String,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub guest_name: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub check_in_time: String,
    pub check_out_time: String,
    pub time_zone: String,
    pub completed_at: Option<DateTime<Utc>>,
    pub checked_in_at: Option<DateTime<Utc>>,
    pub approved_at: Option<DateTime<Utc>>,
    pub checked_out_at: Option<DateTime<Utc>>,
    pub has_arrival_guide: bool,
    pub guest_reviewed: bool,
    pub host_reviewed: bool,
    pub guest_review_published: bool,
    pub host_review_published: bool,
    pub sent_notifications: Vec<String>,
    pub posted_events: Vec<String>,
    pub cancelled_by: String,
    pub report_status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    pub kind: Kind,
    pub recipient: Uuid,
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadNote {
    pub kind: Kind,
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub alerts: Vec<Alert>,
    pub notes: Vec<ThreadNote>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Posted {
    pub conversation_id: Uuid,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlertEvent {
    pub booking_id: Uuid,
    pub kind: Kind,
    pub title: String,
    pub body: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadMessage {
    pub id: Uuid,
    pub conversation_id: Uuid,
    pub sender_role: &'static str,
    pub body: String,
    pub booking_id: Uuid,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ThreadEvent {
    pub conversation_id: Uuid,
    pub message: ThreadMessage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Event {
    Alert(AlertEvent),
    Thread(ThreadEvent),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamAlert {
    pub recipient: Uuid,
    pub booking_id: Uuid,
    pub kind: Kind,
    pub title: String,
    pub body: String,
    pub for_team: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingEmail {
    pub notification_id: Uuid,
    pub account_id: Uuid,
    pub booking_id: Uuid,
    pub kind: Kind,
    pub title: String,
    pub body: String,
    pub for_team: bool,
    pub team_email: String,
    pub conversation_id: Uuid,
    pub category: String,
    pub unsubscribe: Uuid,
    pub as_host: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BookingDetails {
    pub listing_id: Uuid,
    pub listing_title: String,
    pub city: String,
    pub region: String,
    pub address_line1: String,
    pub address_line2: String,
    pub postal_code: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub check_in_time: String,
    pub check_out_time: String,
    pub guest_name: String,
    pub host_name: String,
    pub is_host: bool,
    pub status: String,
    pub nightly_cents: i32,
    pub conversation_id: Uuid,
    pub has_photo: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pick {
    pub listing_id: Uuid,
    pub title: String,
    pub city: String,
    pub region: String,
    pub nightly_cents: i32,
    pub currency: String,
    pub has_photo: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Digest {
    pub account_id: Uuid,
    pub unsubscribe: Uuid,
    pub picks: Vec<Pick>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Interest {
    #[serde(deserialize_with = "web::null_as_default")]
    pub place: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub listing_id: Uuid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EmailPreferences {
    #[serde(deserialize_with = "web::null_as_default")]
    pub picks: bool,
}

#[async_trait]
pub trait InboxStore: Send + Sync {
    async fn list(&self, actor_id: Uuid, limit: i64) -> Result<Inbox, Error>;
    async fn mark_read(
        &self,
        actor_id: Uuid,
        notification_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn mark_all_read(&self, actor_id: Uuid, at: DateTime<Utc>) -> Result<(), Error>;
}

#[async_trait]
pub trait JourneyStore: Send + Sync {
    async fn journeys(&self, after: Uuid, limit: i32) -> Result<Vec<Journey>, Error>;
    async fn deliver_alert(
        &self,
        booking_id: Uuid,
        notification_id: Uuid,
        alert: &Alert,
    ) -> Result<bool, Error>;
    async fn post_note(
        &self,
        booking_id: Uuid,
        message_id: Uuid,
        conversation_id: Uuid,
        note: &ThreadNote,
    ) -> Result<Option<Posted>, Error>;
}

#[async_trait]
pub trait StayCompleter: Send + Sync {
    async fn complete_finished(&self) -> Result<i64, BoxError>;
}

#[async_trait]
pub trait ReviewPublisher: Send + Sync {
    async fn publish_due(&self) -> Result<i64, BoxError>;
}

#[async_trait]
pub trait AutomaticMessages: Send + Sync {
    async fn send_due(&self) -> Result<i64, BoxError>;
}

#[async_trait]
pub trait BookingUpkeep: Send + Sync {
    async fn expire_requests(&self) -> Result<i64, BoxError>;
}

#[async_trait]
pub trait TeamAlertQueue: Send + Sync {
    async fn queue_team_alerts(&self) -> Result<Vec<TeamAlert>, Error>;
}

#[async_trait]
pub trait OutboundMail: Send + Sync {
    async fn send_due(&self) -> (usize, Result<(), Error>);
}

#[async_trait]
pub trait EmailQueue: Send + Sync {
    async fn awaiting_email(
        &self,
        limit: i32,
        include_categorized: bool,
    ) -> Result<Vec<PendingEmail>, Error>;
    async fn record_email_attempt(
        &self,
        notification_id: Uuid,
        delivered: bool,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait EmailSender: Send + Sync {
    async fn send(&self, email: &Email) -> Result<(), BoxError>;
}

#[async_trait]
pub trait EmailAddresses: Send + Sync {
    async fn verified_email(&self, account_id: Uuid) -> Result<String, BoxError>;
}

#[async_trait]
pub trait BookingReader: Send + Sync {
    async fn email_booking(
        &self,
        booking_id: Uuid,
        account_id: Uuid,
    ) -> Result<Option<BookingDetails>, Error>;
}

#[async_trait]
pub trait PicksQueue: Send + Sync {
    async fn picks_due(&self, limit: i32) -> Result<Vec<Digest>, Error>;
    async fn record_picks_attempt(&self, account_id: Uuid, delivered: bool) -> Result<(), Error>;
}

#[async_trait]
pub trait PreferenceStore: Send + Sync {
    async fn preferences(&self, actor_id: Uuid) -> Result<EmailPreferences, Error>;
    async fn save_preferences(
        &self,
        actor_id: Uuid,
        preferences: EmailPreferences,
    ) -> Result<(), Error>;
    async fn save_interest(&self, actor_id: Uuid, kind: &str, subject: &str) -> Result<(), Error>;
}

#[async_trait]
pub trait PreferenceManager: Send + Sync {
    async fn preferences(&self, actor_id: Uuid) -> Result<EmailPreferences, Error>;
    async fn save_preferences(
        &self,
        actor_id: Uuid,
        preferences: EmailPreferences,
    ) -> Result<(), Error>;
    async fn record_interest(&self, actor_id: Uuid, interest: Interest) -> Result<(), Error>;
}

#[async_trait]
pub trait Unsubscriber: Send + Sync {
    async fn unsubscribe(&self, token: Uuid, category: &str) -> Result<bool, Error>;
}

#[async_trait]
pub trait InboxReader: Send + Sync {
    async fn list(&self, actor_id: Uuid) -> Result<Inbox, Error>;
    async fn mark_read(&self, actor_id: Uuid, notification_id: Uuid) -> Result<(), Error>;
    async fn mark_all_read(&self, actor_id: Uuid) -> Result<(), Error>;
}

pub trait Publisher: Send + Sync {
    fn publish(&self, user_id: Uuid, kind: &str, event: &Event);
}

impl Publisher for RealtimeService {
    fn publish(&self, user_id: Uuid, kind: &str, event: &Event) {
        RealtimeService::publish(self, user_id, kind, event);
    }
}

#[cfg(test)]
mod tests;

mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize, Serializer};
use uuid::Uuid;

use crate::auth::BoxError;
use crate::web;

pub use crate::stays::Nudger;
pub use http::{
    ReviewApi, booking_guest_review_summary, booking_guest_reviews, booking_reviews,
    conversation_guest_reviews, create_review, listing_review_summary, listing_reviews,
    pending_reviews, reviews_about_me, reviews_for_listings,
};
pub use service::ReviewService;
pub use store::PostgresReviewStore;

pub const REVIEW_WINDOW: TimeDelta = TimeDelta::days(14);
pub const MIN_SUMMARIZED_REVIEWS: i64 = 3;
pub const MAX_SUMMARY_RUNES: usize = 600;
const MIN_RATING: i64 = 1;
const MAX_RATING: i64 = 5;
const MAX_COMMENT_RUNES: usize = 4000;
const MAX_LISTED_REVIEWS: i64 = 100;
const MAX_BATCH_LISTINGS: usize = 24;
const MAX_PENDING_REVIEWS: i64 = 50;
const MISSING_GUEST_NAME: &str = "Guest";
const MISSING_HOST_NAME: &str = "Host";
const STATUS_COMPLETED: &str = "completed";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Guest,
    Host,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SummarySubject {
    #[default]
    Listing,
    Guest,
}

impl SummarySubject {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Listing => "listing",
            Self::Guest => "guest",
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Categories {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanliness: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accuracy: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub check_in: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub communication: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<i64>,
}

fn whole_as_integer<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

fn whole_as_integer_option<S: Serializer>(
    value: &Option<f64>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => whole_as_integer(value, serializer),
        None => serializer.serialize_none(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct CategoryAverages {
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "whole_as_integer_option"
    )]
    pub cleanliness: Option<f64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "whole_as_integer_option"
    )]
    pub accuracy: Option<f64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "whole_as_integer_option"
    )]
    pub check_in: Option<f64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "whole_as_integer_option"
    )]
    pub communication: Option<f64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "whole_as_integer_option"
    )]
    pub location: Option<f64>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "whole_as_integer_option"
    )]
    pub value: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Review {
    pub id: Uuid,
    #[serde(skip)]
    pub booking_id: Uuid,
    pub listing_id: Uuid,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub listing_title: String,
    pub author_role: Role,
    pub author_name: String,
    pub rating: i64,
    pub comment: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub categories: Option<Categories>,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub published_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CreateReviewInput {
    #[serde(deserialize_with = "web::null_as_default")]
    pub booking_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    pub rating: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub comment: String,
    #[serde(deserialize_with = "http::categories_object")]
    pub categories: Option<Categories>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Booking {
    pub booking_id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub guest_id: Uuid,
    pub host_id: Uuid,
    pub guest_name: String,
    pub host_name: String,
    pub status: String,
    pub completed_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewReview {
    pub review: Review,
    pub guest_id: Uuid,
    pub host_id: Uuid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct BookingReviews {
    pub booking_id: Uuid,
    pub listing_title: String,
    pub role: Role,
    pub subject_name: String,
    pub can_review: bool,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub window_closes_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mine: Option<Review>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theirs: Option<Review>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConversationGuest {
    pub guest_id: Uuid,
    pub guest_name: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ListingReviews {
    pub count: i64,
    #[serde(serialize_with = "whole_as_integer")]
    pub average: f64,
    pub categories: CategoryAverages,
    pub reviews: Vec<Review>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct GuestReviews {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub guest_name: String,
    pub count: i64,
    #[serde(serialize_with = "whole_as_integer")]
    pub average: f64,
    pub reviews: Vec<Review>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct PendingReview {
    pub booking_id: Uuid,
    pub listing_title: String,
    pub role: Role,
    pub subject_name: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub window_closes_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ReviewSummary {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub review_count: i64,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CachedSummary {
    pub fingerprint: String,
    pub review_count: i64,
    pub summary: String,
    pub updated_at: DateTime<Utc>,
    pub checked_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryState {
    pub fingerprint: String,
    pub review_count: i64,
    pub cached: Option<CachedSummary>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryRequest {
    pub subject: SummarySubject,
    pub reviews: Vec<Review>,
    pub current: String,
    pub current_since: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryAnswer {
    pub summary: String,
    pub still_accurate: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid review: {0}")]
    InvalidReview(String),
    #[error("booking is not reviewable")]
    BookingNotReviewable,
    #[error("booking already has a review")]
    ReviewAlreadyExists,
    #[error("the 14 days to review this stay have passed")]
    ReviewWindowClosed,
    #[error("booking not found")]
    BookingNotFound,
    #[error("conversation not found")]
    ConversationNotFound,
    #[error("{context}: {source}")]
    Database {
        context: &'static str,
        source: sqlx::Error,
    },
}

impl From<sqlx::Error> for Error {
    fn from(source: sqlx::Error) -> Self {
        Self::Database {
            context: "review storage",
            source,
        }
    }
}

#[async_trait]
pub trait SummaryStore: Send + Sync {
    async fn summary_state(
        &self,
        actor_id: Uuid,
        subject: SummarySubject,
        subject_id: Uuid,
    ) -> Result<SummaryState, Error>;
    async fn save_summary(
        &self,
        actor_id: Uuid,
        subject: SummarySubject,
        subject_id: Uuid,
        summary: &CachedSummary,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait Summarizer: Send + Sync {
    async fn summarize(&self, request: SummaryRequest) -> Result<SummaryAnswer, BoxError>;
}

#[async_trait]
pub trait SummaryReader: Send + Sync {
    async fn listing_summary(&self, listing_id: Uuid) -> Result<ReviewSummary, Error>;
    async fn booking_guest_summary(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
    ) -> Result<ReviewSummary, Error>;
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Booking, Error>;
    async fn insert(&self, actor_id: Uuid, review: &NewReview) -> Result<(), Error>;
    async fn for_booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Vec<Review>, Error>;
    async fn for_listing(&self, listing_id: Uuid, limit: i64) -> Result<ListingReviews, Error>;
    async fn for_listings(&self, listing_ids: &[Uuid], limit: i64) -> Result<Vec<Review>, Error>;
    async fn about_guest(
        &self,
        actor_id: Uuid,
        guest_id: Uuid,
        limit: i64,
    ) -> Result<GuestReviews, Error>;
    async fn conversation_guest(
        &self,
        host_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<ConversationGuest, Error>;
    async fn pending(
        &self,
        actor_id: Uuid,
        completed_after: DateTime<Utc>,
        limit: i64,
    ) -> Result<Vec<PendingReview>, Error>;
    async fn publish_due(&self) -> Result<i64, Error>;
}

#[async_trait]
pub trait Creator: Send + Sync {
    async fn create_review(
        &self,
        actor_id: Uuid,
        input: CreateReviewInput,
    ) -> Result<Review, Error>;
}

#[async_trait]
pub trait Reader: Send + Sync {
    async fn for_booking(&self, actor_id: Uuid, booking_id: Uuid) -> Result<BookingReviews, Error>;
    async fn for_listing(&self, listing_id: Uuid) -> Result<ListingReviews, Error>;
    async fn for_listings(&self, listing_ids: &[Uuid]) -> Result<Vec<Review>, Error>;
    async fn about_me(&self, actor_id: Uuid) -> Result<GuestReviews, Error>;
    async fn about_booking_guest(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
    ) -> Result<GuestReviews, Error>;
    async fn about_conversation_guest(
        &self,
        host_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<GuestReviews, Error>;
    async fn pending(&self, actor_id: Uuid) -> Result<Vec<PendingReview>, Error>;
}

#[cfg(test)]
mod tests;

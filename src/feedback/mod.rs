mod http;
mod service;
mod store;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::auth::BoxError;
use crate::web;

pub use crate::user_map::AdminChecker;
pub use http::{feedback_screenshot, list_feedback, resolve_feedback, send_feedback};
pub use service::FeedbackService;
pub use store::PostgresFeedbackStore;

pub const KIND_BUG: &str = "bug";
pub const KIND_IDEA: &str = "idea";
pub const STEP_GENERAL: &str = "general";
pub const STEP_BOOKING: &str = "booking";
pub const STEP_HOST_APPROVAL: &str = "host_approval";
pub const STEP_ARRIVAL: &str = "arrival";
pub const STEP_CHECKOUT: &str = "checkout";
pub const STEP_REVIEWS: &str = "reviews";
pub const STEP_PAYOUT: &str = "payout";
pub const PLATFORM_WEB: &str = "web";
pub const PLATFORM_IOS: &str = "ios";

pub const MAX_MESSAGE_RUNES: usize = 4000;
pub const MAX_PAGE_RUNES: usize = 300;
pub const MAX_SCREENSHOT_BYTES: usize = 2 << 20;

const SCREENSHOT_BASE64: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
);

#[derive(Deserialize)]
#[serde(untagged)]
enum EncodedBytes {
    Text(String),
    Numbers(Vec<u8>),
}

fn base64_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    match Option::<EncodedBytes>::deserialize(deserializer)? {
        None => Ok(Vec::new()),
        Some(EncodedBytes::Numbers(bytes)) => Ok(bytes),
        Some(EncodedBytes::Text(text)) => SCREENSHOT_BASE64
            .decode(text.replace(['\r', '\n'], ""))
            .map_err(serde::de::Error::custom),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Submission {
    #[serde(deserialize_with = "web::null_as_default")]
    pub kind: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub step: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub message: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub platform: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub page: String,
    #[serde(deserialize_with = "base64_bytes")]
    pub screenshot: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub id: Uuid,
    pub sender_id: Uuid,
    pub submission: Submission,
    pub screenshot_type: &'static str,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Receipt {
    pub id: Uuid,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub id: Uuid,
    pub sender_name: String,
    pub kind: String,
    pub step: String,
    pub message: String,
    pub platform: String,
    pub page: String,
    pub has_screenshot: bool,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub resolved_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Screenshot {
    pub content_type: String,
    pub data: Vec<u8>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("that feedback is not valid")]
    InvalidFeedback,
    #[error("tell us what happened in 4000 characters or fewer")]
    InvalidMessage,
    #[error("attach a PNG or JPEG screenshot of 2 MB or less")]
    InvalidScreenshot,
    #[error("that feedback was not found")]
    FeedbackNotFound,
    #[error("not found")]
    NotAdmin,
    #[error("check admin: {0}")]
    CheckAdmin(BoxError),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn create(&self, entry: &Entry) -> Result<(), Error>;
    async fn list(&self, admin_id: Uuid, open: bool, limit: i64) -> Result<Vec<Item>, Error>;
    async fn screenshot(&self, admin_id: Uuid, feedback_id: Uuid) -> Result<Screenshot, Error>;
    async fn resolve(
        &self,
        admin_id: Uuid,
        feedback_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;

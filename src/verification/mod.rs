mod barcode;
mod barcode_photo;
mod current;
mod deletion;
mod http;
mod pauses;
pub(crate) mod picture;
mod redaction;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

pub use barcode::{LicenseBarcode, parse_license_barcode};
pub use barcode_photo::{BarcodeReader, BarcodeScanner, ZxingScanner};
pub(crate) use barcode_photo::{scratch_folder, write_private};
pub use current::{
    CompletedReader, CompletedVerification, CurrentChecker, CurrentVerifier, REVERIFY_AFTER,
};
pub use deletion::{DeletionResult, DeletionService, DeletionStore, IdDeleter, RequestedDeletion};
pub use http::{VerificationHttp, delete_id_data, get_status};
pub use pauses::{PAUSE_GRACE, PauseApplier, VerificationPauseService};
pub use redaction::{
    DEFAULT_HOLD_CAP_DAYS, DEFAULT_PURGE_BATCH, DEFAULT_PURGE_INTERVAL, DEFAULT_RETENTION_DAYS,
    DueVerification, RedactionConfig, RedactionReport, RedactionService, RedactionStore,
};
pub use store::PostgresVerificationStore;

pub const STATUS_STALE: &str = "stale";
pub const TEST_PASS_PREFIX: &str = "test_skip_";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Created,
    Pending,
    NeedsReview,
    Completed,
    Failed,
    Declined,
    Expired,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Created => "created",
            Status::Pending => "pending",
            Status::NeedsReview => "needs_review",
            Status::Completed => "completed",
            Status::Failed => "failed",
            Status::Declined => "declined",
            Status::Expired => "expired",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        [
            Status::Created,
            Status::Pending,
            Status::NeedsReview,
            Status::Completed,
            Status::Failed,
            Status::Declined,
            Status::Expired,
        ]
        .into_iter()
        .find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewState {
    Pending,
    Cleared,
    Rejected,
}

impl ReviewState {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(ReviewState::Pending),
            "cleared" => Some(ReviewState::Cleared),
            "rejected" => Some(ReviewState::Rejected),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Attempt {
    pub status: Status,
    pub review: Option<ReviewState>,
    pub revoked: bool,
    pub completed_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IdName {
    pub first: String,
    pub middle: String,
    pub last: String,
    pub suffix: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StatusResponse {
    pub status: String,
    pub verified: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this is not a complete driver's license barcode")]
    NotLicenseBarcode,
    #[error("send a JPEG or PNG photo under 10 MB and 24 megapixels")]
    UnusablePhoto,
    #[error("scan barcode: {0}")]
    Scan(String),
    #[error("{0}: {1}")]
    Scratch(&'static str, #[source] std::io::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error("{0}")]
    Other(String),
}

#[async_trait]
pub trait StatusReader: Send + Sync {
    async fn attempts(&self, account_id: Uuid) -> Result<Vec<Attempt>, Error>;
}

#[async_trait]
pub trait RedactionMarker: Send + Sync {
    async fn mark_redacted(&self, id: Uuid) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;

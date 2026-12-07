mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;

pub use http::{confirm_age, get_status, grant_consent, require_adult};
pub use service::ComplianceService;
pub use store::PostgresComplianceStore;

pub const MINIMUM_AGE: i32 = 18;
pub const CONSENT_BIOMETRIC: &str = "biometric";
pub const CODE_AGE_CONFIRMATION_REQUIRED: &str = "age_confirmation_required";
pub const CODE_UNDERAGE: &str = "underage";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consent {
    pub id: Uuid,
    pub account_id: Uuid,
    pub kind: String,
    pub policy_version: String,
    pub granted_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Status {
    pub adult_confirmed: bool,
    pub biometric_consent: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("date of birth is invalid")]
    InvalidDateOfBirth,
    #[error("account holder must be 18 or older")]
    Underage,
    #[error("consent kind or policy version is invalid")]
    InvalidConsent,
    #[error("compliance storage: {0}")]
    Database(#[from] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn save_age(&self, account_id: Uuid, date_of_birth: NaiveDate) -> Result<(), Error>;
    async fn has_age(&self, account_id: Uuid) -> Result<bool, Error>;
    async fn save_consent(&self, consent: &Consent) -> Result<(), Error>;
    async fn has_consent(&self, account_id: Uuid, kind: &str) -> Result<bool, Error>;
}

#[cfg(test)]
mod tests;

mod application;
mod client;
mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub use application::{Application, Invalid, OnFile};
pub use client::{SANDBOX_ADDRESS, TalusClient};
pub use http::{
    TalusApi, application, payments_status, save_application, start_onboarding, webhook,
};
pub use service::{PaymentsService, settings_from_lookup};
pub use store::PostgresMerchantStore;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("add an email to your account before setting up payments")]
    ContactMissing,
    #[error("the payments provider refused our request")]
    Refused,
    #[error("a merchant with that email already exists at the payments provider")]
    AlreadyExists,
    #[error("the payments provider did not answer, try again")]
    Unavailable,
    #[error("{0}")]
    Invalid(String),
    #[error("your details are locked while they are reviewed")]
    Locked,
    #[error("{0}")]
    Other(#[source] BoxError),
}

#[derive(Clone, Default, PartialEq, Eq)]
pub struct ApiCredentials {
    pub account_id: String,
    pub secret_key: String,
}

impl std::fmt::Debug for ApiCredentials {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("ApiCredentials([redacted])")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Merchant {
    pub id: String,
    #[serde(rename = "lead_onboarding_status")]
    pub onboarding: String,
    #[serde(rename = "payment_onboarding_status")]
    pub payments: String,
    pub deactivated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PaymentsState {
    #[default]
    NotStarted,
    InProgress,
    ReadyToSign,
    InReview,
    NeedsAttention,
    Ready,
    Declined,
    Deactivated,
}

impl Merchant {
    pub fn state(&self) -> PaymentsState {
        if self.deactivated {
            return PaymentsState::Deactivated;
        }
        if self.payments == "ONBOARDED" {
            return PaymentsState::Ready;
        }
        match self.onboarding.as_str() {
            "FAILED" => PaymentsState::Declined,
            "READY_TO_SIGN" => PaymentsState::ReadyToSign,
            "PENDED" | "APPROVED_ON_HOLD" => PaymentsState::NeedsAttention,
            "COMPLETED" | "KYC_IN_PROGRESS" | "APPROVED" => PaymentsState::InReview,
            _ if self.payments == "FAILED" => PaymentsState::NeedsAttention,
            _ => PaymentsState::InProgress,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostContact {
    pub email: String,
    pub first_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MerchantEvent {
    pub merchant: Merchant,
    pub sent_at: DateTime<Utc>,
}

#[async_trait]
pub trait Gateway: Send + Sync {
    async fn create_merchant(&self, contact: &HostContact) -> Result<Merchant, Error>;
    async fn merchant(&self, merchant_id: &str) -> Result<Merchant, Error>;
    async fn onboarding_link(&self, merchant_id: &str, return_url: &str) -> Result<String, Error>;
    async fn application(&self, merchant_id: &str) -> Result<Option<Application>, Error>;
    async fn update_application(
        &self,
        merchant_id: &str,
        application: &serde_json::Value,
    ) -> Result<Merchant, Error>;
    async fn review_link(&self, merchant_id: &str) -> Result<Option<String>, Error>;
}

#[async_trait]
pub trait MerchantStore: Send + Sync {
    async fn merchant_for(&self, host_id: Uuid) -> Result<Option<Merchant>, Error>;
    async fn keep(&self, host_id: Uuid, merchant: &Merchant) -> Result<(), Error>;
    async fn record(&self, event: &MerchantEvent) -> Result<bool, Error>;
}

#[async_trait]
pub trait Contacts: Send + Sync {
    async fn contact(&self, host_id: Uuid) -> Result<HostContact, Error>;
}

#[cfg(test)]
mod tests;

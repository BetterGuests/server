mod hash;
mod http;
mod policy;
mod service;
mod store;

use async_trait::async_trait;
use chrono::NaiveDate;
use serde::Serialize;
use uuid::Uuid;

pub use crate::guest_tier::VerificationChecker;
pub use hash::{HashError, Hasher};
pub use http::{
    accept_agreement, link_clearance, listing_requirement, requirements, status, sync_phone,
    team_requirement,
};
pub use policy::{
    AGREEMENT_VERSION, DEFAULT_THRESHOLDS, Decision, Facts, Level, Step, Thresholds, Trigger,
    evaluate,
};
pub use service::Service;
pub use store::PostgresStore;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the guest agreement changed; read it again")]
    AgreementOutdated,
    #[error("verify a mobile number first")]
    NoVerifiedPhone,
    #[error("give a reason (up to 300 characters)")]
    ReasonRequired,
    #[error("choose check-in and check-out dates")]
    BadDates,
    #[error("listing not found")]
    ListingNotFound,
    #[error("only the listing's host can change this")]
    NotListingHost,
    #[error("only the BetterGuests team can do this")]
    NotAdmin,
    #[error("{0}: {1}")]
    Database(String, #[source] sqlx::Error),
    #[error(transparent)]
    Storage(#[from] sqlx::Error),
    #[error("{0}: {1}")]
    Check(&'static str, #[source] anyhow::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountFacts {
    pub phone_verified: bool,
    pub agreement_version: String,
    pub completed_stays: i64,
    pub team_requires_id: bool,
    pub shared_identifier: bool,
    pub linked_to_ban: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ListingFacts {
    pub requires_id: bool,
    pub nightly_price_cents: i64,
    pub time_zone: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Status {
    pub phone_verified: bool,
    pub agreement_accepted: bool,
    pub current_agreement_version: String,
    pub id_verified: bool,
    pub completed_stays: i64,
    pub team_requires_id: bool,
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn account(&self, account_id: Uuid) -> Result<AccountFacts, Error>;
    async fn listing(&self, account_id: Uuid, listing_id: Uuid) -> Result<ListingFacts, Error>;
    async fn stay_cents(
        &self,
        account_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<i64, Error>;
    async fn add_identifier(&self, account_id: Uuid, kind: &str, hash: &[u8]) -> Result<(), Error>;
    async fn remove_phone(&self, account_id: Uuid) -> Result<(), Error>;
    async fn accept_agreement(&self, account_id: Uuid, version: &str) -> Result<(), Error>;
    async fn set_listing_requirement(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        required: bool,
    ) -> Result<(), Error>;
    async fn listing_requirement(&self, host_id: Uuid, listing_id: Uuid) -> Result<bool, Error>;
    async fn set_team_requirement(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        required: bool,
        reason: &str,
    ) -> Result<(), Error>;
    async fn set_link_clearance(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        cleared: bool,
        reason: &str,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait PhoneSource: Send + Sync {
    async fn verified_phone(&self, account_id: Uuid) -> anyhow::Result<String>;
}

#[cfg(test)]
mod tests;

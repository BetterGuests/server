mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::auth::BoxError;
use crate::verification::PostgresVerificationStore;
use crate::web;

pub use crate::user_map::AdminChecker;
pub use http::{ask_manual_check, list_manual_checks, verify_manual_check};
pub use service::ManualIdService;
pub use store::PostgresManualIdStore;

pub const PASS_PREFIX: &str = "manual_call_";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Request {
    pub account_id: Uuid,
    pub name: String,
    pub email: String,
    pub issuer: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub requested_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("a manual check is only for New Hampshire and Rhode Island residents")]
    NotPassportOnly,
    #[error("not found")]
    NotFound,
    #[error("check admin: {0}")]
    CheckAdmin(BoxError),
    #[error("record manual ID pass: {0}")]
    RecordPass(BoxError),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn request(&self, account_id: Uuid, issuer: &str, at: DateTime<Utc>)
    -> Result<(), Error>;
    async fn open(&self, admin_id: Uuid) -> Result<Vec<Request>, Error>;
    async fn mark_verified(
        &self,
        admin_id: Uuid,
        account_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait PassRecorder: Send + Sync {
    async fn record_pass(
        &self,
        account_id: Uuid,
        reference: &str,
        at: DateTime<Utc>,
    ) -> Result<(), BoxError>;
}

#[async_trait]
impl PassRecorder for PostgresVerificationStore {
    async fn record_pass(
        &self,
        account_id: Uuid,
        reference: &str,
        at: DateTime<Utc>,
    ) -> Result<(), BoxError> {
        PostgresVerificationStore::record_pass(self, account_id, reference, at).await?;
        Ok(())
    }
}

#[async_trait]
pub trait EmailLookup: Send + Sync {
    async fn verified_email(&self, account_id: Uuid) -> Result<String, BoxError>;
}

#[cfg(test)]
mod tests;

mod http;
mod service;
mod store;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use uuid::Uuid;

use crate::auth::{BoxError, ClerkUsers};
use crate::cancellations::{self, CancellationService};
use crate::realtime::RealtimeService;
use crate::verification::IdDeleter;

pub use http::{delete_account, preview_deletion};
pub use service::AccountDeletionService;
pub use store::PostgresAccountDeletionStore;

pub const BLOCKED_CODE: &str = "account_deletion_blocked";

const CLOSURE_BATCH: i32 = 50;
const CLOSURE_INTERVAL: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocker {
    pub reason: String,
    pub booking_id: Uuid,
    pub listing_title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Preview {
    pub allowed: bool,
    pub blockers: Vec<Blocker>,
    #[serde(rename = "hosted_stays_to_cancel")]
    pub hosted_stays_to_void: usize,
    pub trips_ahead: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignIn {
    pub can_delete: bool,
    pub emails: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Closure {
    pub account_id: Uuid,
    pub clerk_user_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("finish your open bookings before deleting your account")]
    Blocked(Option<Vec<Blocker>>),
    #[error("deleting is turned off for your account, contact support")]
    TurnedOff,
    #[error("sign-in not found")]
    NoSuchLogin,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error("{0}: {1}")]
    Step(String, #[source] BoxError),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn clerk_user_id(&self, account_id: Uuid) -> Result<String, Error>;
    async fn blockers(&self, account_id: Uuid) -> Result<Vec<Blocker>, Error>;
    async fn hosted_stays_ahead(&self, account_id: Uuid) -> Result<Vec<Uuid>, Error>;
    async fn trips_ahead(&self, account_id: Uuid) -> Result<i64, Error>;
    async fn delete_data(&self, account_id: Uuid, emails: &[String]) -> Result<(), Error>;
    async fn remove_finished_stay_data(&self) -> Result<(), Error>;
    async fn closures(&self, limit: i32) -> Result<Vec<Closure>, Error>;
    async fn mark_sign_in_removed(&self, account_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait SignIns: Send + Sync {
    async fn sign_in(&self, clerk_user_id: &str) -> Result<SignIn, BoxError>;
    async fn remove_sign_in(&self, clerk_user_id: &str) -> Result<(), BoxError>;
}

#[async_trait]
impl SignIns for ClerkUsers {
    async fn sign_in(&self, clerk_user_id: &str) -> Result<SignIn, BoxError> {
        let found = ClerkUsers::sign_in(self, clerk_user_id).await?;
        Ok(SignIn {
            can_delete: found.can_delete,
            emails: found.emails,
        })
    }

    async fn remove_sign_in(&self, clerk_user_id: &str) -> Result<(), BoxError> {
        self.remove(clerk_user_id).await
    }
}

#[async_trait]
pub trait Canceller: Send + Sync {
    async fn options(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<cancellations::Options, cancellations::Error>;
    async fn cancel(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<cancellations::Options, cancellations::Error>;
}

#[async_trait]
impl Canceller for CancellationService {
    async fn options(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<cancellations::Options, cancellations::Error> {
        CancellationService::options(self, actor_id, booking_id).await
    }

    async fn cancel(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
    ) -> Result<cancellations::Options, cancellations::Error> {
        CancellationService::cancel(self, actor_id, booking_id).await
    }
}

pub trait Disconnector: Send + Sync {
    fn disconnect(&self, account_id: Uuid);
}

impl Disconnector for RealtimeService {
    fn disconnect(&self, account_id: Uuid) {
        RealtimeService::disconnect(self, account_id);
    }
}

#[derive(Clone)]
pub struct Dependencies {
    pub store: Arc<dyn Store>,
    pub sign_ins: Arc<dyn SignIns>,
    pub canceller: Arc<dyn Canceller>,
    pub id_data: Arc<dyn IdDeleter>,
    pub disconnector: Arc<dyn Disconnector>,
}

#[cfg(test)]
mod tests;

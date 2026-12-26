mod events;
mod http;
mod service;
mod settings;
pub(crate) mod signature;
mod store;
mod stripe;

use async_trait::async_trait;
use serde::Serialize;
use uuid::Uuid;

pub use crate::stripe_api::StripeFailure;
pub use events::{Event, EventHandler, EventReceiver, Feed};
pub use http::{sign_up, status, webhook};
pub use service::Service;
pub use settings::{GuestPayments, signing_secrets};
pub use store::PostgresStore;
pub use stripe::StripeGateway;

const TRANSFERS_CLOSED: &str = "closed";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("guest payments are not on for this account")]
    Off,
    #[error("add an email to your account first")]
    EmailNeeded,
    #[error("sign-up is already starting, try again in a minute")]
    AlreadyStarting,
    #[error("{action}: {failure}")]
    Stripe {
        action: &'static str,
        failure: StripeFailure,
    },
    #[error("{action}: {source}")]
    Database {
        action: &'static str,
        source: sqlx::Error,
    },
    #[error("{0}")]
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SignUp {
    NotStarted,
    NeedsDetails,
    Ready,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Status {
    pub status: SignUp,
    pub stripe_is_checking: bool,
    pub guest_payments_on: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccountState {
    pub transfers_status: String,
    pub payouts_status: String,
    pub details_needed: bool,
}

#[async_trait]
pub trait HostEmails: Send + Sync {
    async fn verified_email(&self, host_id: Uuid) -> anyhow::Result<Option<String>>;
}

#[cfg(test)]
mod tests;

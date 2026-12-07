mod service;
mod store;

use async_trait::async_trait;
use serde::Serialize;
use uuid::Uuid;

pub use service::{GuestTierService, tier_for};
pub use store::PostgresGuestTierStore;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    #[default]
    New,
    Good,
    Great,
    Top,
}

impl Tier {
    pub const ALL: [Tier; 4] = [Tier::New, Tier::Good, Tier::Great, Tier::Top];

    pub fn as_str(self) -> &'static str {
        match self {
            Tier::New => "new",
            Tier::Good => "good",
            Tier::Great => "great",
            Tier::Top => "top",
        }
    }

    pub fn parse(value: &str) -> Option<Tier> {
        Tier::ALL.into_iter().find(|tier| tier.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Facts {
    pub id_verified: bool,
    pub banned: bool,
    pub completed_stays: i64,
    pub review_count: i64,
    pub average_rating: f64,
    pub recent_cancellations: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("load guest tier facts: {0}")]
    Facts(#[source] anyhow::Error),
    #[error("check guest verification: {0}")]
    Verification(#[source] anyhow::Error),
}

#[async_trait]
pub trait FactsStore: Send + Sync {
    async fn facts(&self, guest_id: Uuid) -> anyhow::Result<Facts>;
}

#[async_trait]
pub trait VerificationChecker: Send + Sync {
    async fn current_verification_id(&self, account_id: Uuid) -> anyhow::Result<Option<Uuid>>;
}

#[cfg(test)]
mod tests;

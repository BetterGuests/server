mod http;
mod service;
mod store;

use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::guest_tier::{self, GuestTierService, Tier};
use crate::web;

pub use http::{get, guest_listing_discounts, put};
pub use service::HostDiscountService;
pub use store::PostgresHostDiscountStore;

pub const MAX_PERCENT: i64 = 20;

pub type Percents = HashMap<Tier, i64>;

pub fn default_percent(tier: Tier) -> i64 {
    match tier {
        Tier::New => 0,
        Tier::Good => 5,
        Tier::Great => 10,
        Tier::Top => 15,
    }
}

fn label(tier: Tier) -> &'static str {
    match tier {
        Tier::New => "New guests",
        Tier::Good => "Good guests",
        Tier::Great => "Great guests",
        Tier::Top => "Top guests",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TierSetting {
    pub tier: String,
    pub label: String,
    pub percent: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub tiers: Vec<TierSetting>,
    pub max_percent: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TierChange {
    #[serde(deserialize_with = "web::null_as_default")]
    pub tier: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub percent: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("send each of the four guest tiers exactly once: new, good, great and top")]
    InvalidTiers,
    #[error("each discount must be a whole number from 0 to 20 percent")]
    InvalidPercent,
    #[error(transparent)]
    Tier(#[from] guest_tier::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn percents(&self, acting_user_id: Uuid, host_id: Uuid) -> Result<Percents, Error>;
    async fn replace(&self, host_id: Uuid, percents: &Percents) -> Result<(), Error>;
    async fn listing_host(
        &self,
        acting_user_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<Uuid>, Error>;
    async fn published_hosts(&self, acting_user_id: Uuid) -> Result<HashMap<Uuid, Uuid>, Error>;
}

#[async_trait]
pub trait TierResolver: Send + Sync {
    async fn tier_of(&self, guest_id: Uuid) -> Result<Tier, Error>;
}

#[async_trait]
impl TierResolver for GuestTierService {
    async fn tier_of(&self, guest_id: Uuid) -> Result<Tier, Error> {
        Ok(GuestTierService::tier_of(self, guest_id).await?)
    }
}

#[async_trait]
pub trait Manager: Send + Sync {
    async fn tiers(&self, host_id: Uuid) -> Result<Settings, Error>;
    async fn set_tiers(&self, host_id: Uuid, changes: &[TierChange]) -> Result<Settings, Error>;
    async fn listing_percents(&self, guest_id: Uuid) -> Result<HashMap<Uuid, i64>, Error>;
}

#[cfg(test)]
mod tests;

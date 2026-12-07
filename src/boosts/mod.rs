mod http;
mod service;
mod store;

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::host_billing::{self, OneOffCharge};
use crate::listings;

pub use http::{overview, purchase, resume_renewing, stop_renewing};
pub use service::Service;
pub use store::PostgresStore;

pub const PERIOD: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub const CURRENCY: &str = "usd";
pub const STATUS_ACTIVE: &str = "active";
pub const STATUS_ENDED: &str = "ended";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("pick Spotlight, Featured or Premier")]
    UnknownTier,
    #[error("listing not found")]
    ListingMissing,
    #[error("you can only boost your own listing")]
    NotOwner,
    #[error("publish the listing before boosting it")]
    NotPublished,
    #[error("this listing is already boosted")]
    AlreadyBoosted,
    #[error("this listing has no active boost")]
    NoBoost,
    #[error("add a card to boost a listing")]
    NoCard,
    #[error("fix your failed payment before boosting")]
    OnHold,
    #[error(transparent)]
    Billing(#[from] host_billing::Error),
    #[error("charge boost: {0}")]
    Charge(host_billing::Error),
    #[error("{action}: {source}")]
    Database {
        action: &'static str,
        source: sqlx::Error,
    },
    #[error("{0}")]
    Other(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tier {
    pub level: i64,
    pub key: &'static str,
    pub name: &'static str,
    pub price_cents: i64,
    pub placements: Vec<&'static str>,
}

const CATALOG: [(i64, &str, &str, i64); 3] = [
    (1, "spotlight", "Spotlight", 2495),
    (2, "featured", "Featured", 4995),
    (3, "premier", "Premier", 9995),
];

const PLACEMENT_ORDER: [&str; 4] = [
    listings::PLACEMENT_SEARCH,
    listings::PLACEMENT_MAP,
    listings::PLACEMENT_HOME,
    listings::PLACEMENT_SAVED,
];

pub fn tiers() -> Vec<Tier> {
    CATALOG
        .iter()
        .map(|&(level, key, name, price_cents)| Tier {
            level,
            key,
            name,
            price_cents,
            placements: placements_for(level),
        })
        .collect()
}

fn placements_for(level: i64) -> Vec<&'static str> {
    PLACEMENT_ORDER
        .into_iter()
        .filter(|placement| level >= listings::placement_min_tier(placement).unwrap_or_default())
        .collect()
}

pub fn tier_by_key(key: &str) -> Option<Tier> {
    tiers().into_iter().find(|tier| tier.key == key)
}

pub fn tier_by_level(level: i64) -> Option<Tier> {
    tiers().into_iter().find(|tier| tier.level == level)
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Boost {
    pub id: Uuid,
    pub listing_id: Uuid,
    #[serde(skip)]
    pub host_id: Uuid,
    pub tier: String,
    pub tier_level: i64,
    pub price_cents: i64,
    pub currency: String,
    pub status: String,
    pub auto_renew: bool,
    #[serde(serialize_with = "crate::web::rfc3339")]
    pub starts_at: DateTime<Utc>,
    #[serde(serialize_with = "crate::web::rfc3339")]
    pub ends_at: DateTime<Utc>,
    pub periods_paid: i64,
    #[serde(skip)]
    pub payment_intent_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Overview {
    pub tiers: Vec<Tier>,
    pub boosts: Vec<Boost>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ListingState {
    pub host_id: Uuid,
    pub published: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueBoost {
    pub id: Uuid,
    pub host_id: Uuid,
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<ListingState, Error>;
    async fn create(&self, boost: &Boost) -> Result<(), Error>;
    async fn active_for_host(&self, host_id: Uuid, now: DateTime<Utc>)
    -> Result<Vec<Boost>, Error>;
    async fn get(&self, host_id: Uuid, boost_id: Uuid) -> Result<Option<Boost>, Error>;
    async fn set_auto_renew(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        auto_renew: bool,
        now: DateTime<Utc>,
    ) -> Result<Boost, Error>;
    async fn extend(
        &self,
        boost: &Boost,
        ends_at: DateTime<Utc>,
        payment_intent_id: &str,
    ) -> Result<(), Error>;
    async fn end(&self, boost: &Boost) -> Result<(), Error>;
    async fn due(&self, limit: i64) -> Result<Vec<DueBoost>, Error>;
}

#[async_trait]
pub trait Charger: Send + Sync {
    async fn charge_once(&self, charge: &OneOffCharge) -> Result<String, host_billing::Error>;
    async fn refund_once(
        &self,
        payment_intent_id: &str,
        reference: &str,
    ) -> Result<(), host_billing::Error>;
    async fn has_card(&self, host_id: Uuid) -> Result<bool, host_billing::Error>;
    async fn on_hold(&self, host_id: Uuid) -> Result<bool, host_billing::Error>;
}

#[async_trait]
impl Charger for host_billing::Service {
    async fn charge_once(&self, charge: &OneOffCharge) -> Result<String, host_billing::Error> {
        host_billing::Service::charge_once(self, charge).await
    }

    async fn refund_once(
        &self,
        payment_intent_id: &str,
        reference: &str,
    ) -> Result<(), host_billing::Error> {
        host_billing::Service::refund_once(self, payment_intent_id, reference).await
    }

    async fn has_card(&self, host_id: Uuid) -> Result<bool, host_billing::Error> {
        host_billing::Service::has_card(self, host_id).await
    }

    async fn on_hold(&self, host_id: Uuid) -> Result<bool, host_billing::Error> {
        host_billing::Service::on_hold(self, host_id).await
    }
}

#[cfg(test)]
mod tests;

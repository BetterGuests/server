use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use super::{
    Error, MAX_PERCENT, Manager, Percents, Settings, Store, TierChange, TierResolver, TierSetting,
    default_percent, label,
};
use crate::guest_tier::Tier;
use crate::pricing::{self, GuestDiscounts};

pub struct HostDiscountService {
    store: Arc<dyn Store>,
    tiers: Arc<dyn TierResolver>,
}

impl HostDiscountService {
    pub fn new(store: Arc<dyn Store>, tiers: Arc<dyn TierResolver>) -> Self {
        Self { store, tiers }
    }

    pub async fn tiers(&self, host_id: Uuid) -> Result<Settings, Error> {
        let stored = self.store.percents(host_id, host_id).await?;
        Ok(settings_from(&with_defaults(&stored)))
    }

    pub async fn set_tiers(
        &self,
        host_id: Uuid,
        changes: &[TierChange],
    ) -> Result<Settings, Error> {
        let percents = validate_changes(changes)?;
        self.store.replace(host_id, &percents).await?;
        Ok(settings_from(&percents))
    }

    pub async fn guest_discount(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(Tier, i64), Error> {
        let tier = self.tiers.tier_of(guest_id).await?;
        let host_id = self.store.listing_host(guest_id, listing_id).await?;
        let Some(host_id) = host_id.filter(|host_id| *host_id != guest_id) else {
            return Ok((tier, 0));
        };
        let stored = self.store.percents(guest_id, host_id).await?;
        Ok((tier, percent_for_tier(&stored, tier)))
    }

    pub async fn listing_percents(&self, guest_id: Uuid) -> Result<HashMap<Uuid, i64>, Error> {
        let tier = self.tiers.tier_of(guest_id).await?;
        let hosts = self.store.published_hosts(guest_id).await?;
        let mut percent_by_host = HashMap::new();
        let mut percents = HashMap::new();
        for (listing_id, host_id) in hosts {
            if host_id == guest_id {
                continue;
            }
            let percent = match percent_by_host.get(&host_id) {
                Some(percent) => *percent,
                None => {
                    let stored = self.store.percents(guest_id, host_id).await?;
                    let percent = percent_for_tier(&stored, tier);
                    percent_by_host.insert(host_id, percent);
                    percent
                }
            };
            if percent > 0 {
                percents.insert(listing_id, percent);
            }
        }
        Ok(percents)
    }

    pub async fn percent_for(&self, guest_id: Uuid, listing_id: Uuid) -> Result<i64, Error> {
        let (_, percent) = self.guest_discount(guest_id, listing_id).await?;
        Ok(percent)
    }
}

#[async_trait]
impl Manager for HostDiscountService {
    async fn tiers(&self, host_id: Uuid) -> Result<Settings, Error> {
        HostDiscountService::tiers(self, host_id).await
    }

    async fn set_tiers(&self, host_id: Uuid, changes: &[TierChange]) -> Result<Settings, Error> {
        HostDiscountService::set_tiers(self, host_id, changes).await
    }

    async fn listing_percents(&self, guest_id: Uuid) -> Result<HashMap<Uuid, i64>, Error> {
        HostDiscountService::listing_percents(self, guest_id).await
    }
}

#[async_trait]
impl GuestDiscounts for HostDiscountService {
    async fn guest_discount(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(String, i64), pricing::Error> {
        let (tier, percent) = HostDiscountService::guest_discount(self, guest_id, listing_id)
            .await
            .map_err(|error| pricing::Error::Discount(error.into()))?;
        Ok((tier.as_str().to_owned(), percent))
    }
}

fn percent_for_tier(stored: &Percents, tier: Tier) -> i64 {
    stored
        .get(&tier)
        .copied()
        .unwrap_or_else(|| default_percent(tier))
}

pub(super) fn with_defaults(stored: &Percents) -> Percents {
    Tier::ALL
        .into_iter()
        .map(|tier| (tier, percent_for_tier(stored, tier)))
        .collect()
}

pub(super) fn settings_from(percents: &Percents) -> Settings {
    Settings {
        tiers: Tier::ALL
            .into_iter()
            .map(|tier| TierSetting {
                tier: tier.as_str().to_owned(),
                label: label(tier).to_owned(),
                percent: percents.get(&tier).copied().unwrap_or_default(),
            })
            .collect(),
        max_percent: MAX_PERCENT,
    }
}

fn validate_changes(changes: &[TierChange]) -> Result<Percents, Error> {
    if changes.len() != Tier::ALL.len() {
        return Err(Error::InvalidTiers);
    }
    let mut percents = Percents::new();
    for change in changes {
        let tier = Tier::parse(&change.tier).ok_or(Error::InvalidTiers)?;
        if percents.contains_key(&tier) {
            return Err(Error::InvalidTiers);
        }
        if !(0..=MAX_PERCENT).contains(&change.percent) {
            return Err(Error::InvalidPercent);
        }
        percents.insert(tier, change.percent);
    }
    Ok(percents)
}

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::time::{Instant, MissedTickBehavior};
use tracing::Instrument;
use uuid::Uuid;

use super::{
    Boost, CURRENCY, Charger, DueBoost, Error, Overview, PERIOD, STATUS_ACTIVE, Store, Tier,
    tier_by_key, tier_by_level, tiers,
};
use crate::host_billing::{self, OneOffCharge};

const RENEW_EVERY: Duration = Duration::from_secs(10 * 60);
const RENEW_BATCH_SIZE: i64 = 50;
const PAYMENT_TIMEOUT: Duration = Duration::from_secs(50);
pub(super) const RENEWAL_RETRY_WINDOW: Duration = Duration::from_secs(20 * 60 * 60);

#[derive(Clone)]
pub struct Service {
    store: Arc<dyn Store>,
    charger: Arc<dyn Charger>,
    now: fn() -> DateTime<Utc>,
}

impl Service {
    pub fn new(store: Arc<dyn Store>, charger: Arc<dyn Charger>) -> Self {
        Self {
            store,
            charger,
            now: Utc::now,
        }
    }

    pub async fn overview(&self, host_id: Uuid) -> Result<Overview, Error> {
        let boosts = self.store.active_for_host(host_id, (self.now)()).await?;
        Ok(Overview {
            tiers: tiers(),
            boosts,
        })
    }

    pub async fn purchase(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        tier_key: &str,
        auto_renew: bool,
    ) -> Result<Boost, Error> {
        let tier = tier_by_key(tier_key).ok_or(Error::UnknownTier)?;
        let state = self.store.listing(host_id, listing_id).await?;
        if state.host_id != host_id {
            return Err(Error::NotOwner);
        }
        if !state.published {
            return Err(Error::NotPublished);
        }
        self.require_billing_ready(host_id).await?;
        let now = (self.now)();
        let existing = self.store.active_for_host(host_id, now).await?;
        if existing.iter().any(|boost| boost.listing_id == listing_id) {
            return Err(Error::AlreadyBoosted);
        }
        let boost = Boost {
            id: Uuid::new_v4(),
            listing_id,
            host_id,
            tier: tier.key.to_owned(),
            tier_level: tier.level,
            price_cents: tier.price_cents,
            currency: CURRENCY.to_owned(),
            status: STATUS_ACTIVE.to_owned(),
            auto_renew,
            starts_at: now,
            ends_at: now + PERIOD,
            periods_paid: 1,
            payment_intent_id: String::new(),
        };
        let service = self.clone();
        let paid = async move { service.pay_and_save(boost, &tier).await };
        tokio::spawn(paid.in_current_span())
            .await
            .unwrap_or_else(|failure| Err(Error::Other(failure.to_string())))
    }

    async fn pay_and_save(&self, mut boost: Boost, tier: &Tier) -> Result<Boost, Error> {
        let deadline = Instant::now() + PAYMENT_TIMEOUT;
        let reference = format!("boost-{}", boost.id);
        let charge = charge_for(&boost, tier, reference.clone());
        let intent = match self.charger.charge_once(&charge).await {
            Ok(intent) => intent,
            Err(error) => {
                if error.is_outcome_unknown() {
                    tracing::error!(
                        reference = %reference,
                        host_id = %boost.host_id,
                        error = %error,
                        "Boost charge outcome unknown, check Stripe and refund if it was taken"
                    );
                }
                return Err(translate_charge_error(error));
            }
        };
        boost.payment_intent_id = intent.clone();
        let saved = tokio::time::timeout_at(deadline, self.store.create(&boost))
            .await
            .unwrap_or_else(|_| {
                Err(Error::Other(
                    "insert listing boost: context deadline exceeded".to_owned(),
                ))
            });
        if let Err(error) = saved {
            if let Err(refund_error) = self.charger.refund_once(&intent, &reference).await {
                tracing::error!(
                    boost_id = %boost.id,
                    error = %refund_error,
                    "Refund boost after save failed"
                );
            }
            return Err(error);
        }
        Ok(boost)
    }

    pub async fn stop_renewing(&self, host_id: Uuid, listing_id: Uuid) -> Result<Boost, Error> {
        self.store
            .set_auto_renew(host_id, listing_id, false, (self.now)())
            .await
    }

    pub async fn resume_renewing(&self, host_id: Uuid, listing_id: Uuid) -> Result<Boost, Error> {
        self.store
            .set_auto_renew(host_id, listing_id, true, (self.now)())
            .await
    }

    pub async fn renew(&self) -> Result<usize, Error> {
        let due = self.store.due(RENEW_BATCH_SIZE).await?;
        for item in &due {
            if let Err(error) = self.renew_one(*item).await {
                tracing::error!(boost_id = %item.id, error = %error, "Renew boost");
            }
        }
        Ok(due.len())
    }

    async fn renew_one(&self, item: DueBoost) -> Result<(), Error> {
        let Some(boost) = self.store.get(item.host_id, item.id).await? else {
            return Ok(());
        };
        if boost.status != STATUS_ACTIVE {
            return Ok(());
        }
        if !boost.auto_renew {
            return self.store.end(&boost).await;
        }
        match self.require_billing_ready(boost.host_id).await {
            Err(Error::NoCard | Error::OnHold) => return self.store.end(&boost).await,
            other => other?,
        }
        let Some(tier) = tier_by_level(boost.tier_level) else {
            return self.store.end(&boost).await;
        };
        let reference = format!("boost-{}-{}", boost.id, boost.periods_paid + 1);
        let charge = charge_for(&boost, &tier, reference);
        match self.charger.charge_once(&charge).await {
            Ok(intent) => {
                let ends_at = next_end(boost.ends_at, (self.now)());
                self.store.extend(&boost, ends_at, &intent).await
            }
            Err(error) if !error.is_card_refusal() && self.within_retry_window(&boost) => Err(
                Error::Other(format!("renewal left for the next run: {error}")),
            ),
            Err(error) => {
                tracing::warn!(boost_id = %boost.id, error = %error, "Boost renewal charge failed");
                self.store.end(&boost).await
            }
        }
    }

    fn within_retry_window(&self, boost: &Boost) -> bool {
        (self.now)() < boost.ends_at + RENEWAL_RETRY_WINDOW
    }

    async fn require_billing_ready(&self, host_id: Uuid) -> Result<(), Error> {
        if !self.charger.has_card(host_id).await? {
            return Err(Error::NoCard);
        }
        if self.charger.on_hold(host_id).await? {
            return Err(Error::OnHold);
        }
        Ok(())
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval_at(Instant::now() + RENEW_EVERY, RENEW_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.renew().await {
                tracing::error!(error = %error, "Renew boosts");
            }
        }
    }
}

pub(super) fn next_end(ends_at: DateTime<Utc>, now: DateTime<Utc>) -> DateTime<Utc> {
    ends_at.max(now) + PERIOD
}

fn charge_for(boost: &Boost, tier: &Tier, reference: String) -> OneOffCharge {
    OneOffCharge {
        host_id: boost.host_id,
        listing_id: boost.listing_id,
        amount_cents: tier.price_cents,
        currency: boost.currency.clone(),
        description: format!("Better Guests {} boost, 30 days", tier.name),
        reference,
    }
}

fn translate_charge_error(error: host_billing::Error) -> Error {
    match error {
        host_billing::Error::NoCard => Error::NoCard,
        other => Error::Charge(other),
    }
}

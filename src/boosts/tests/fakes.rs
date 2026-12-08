use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::super::*;
use crate::host_billing;

#[derive(Default)]
pub struct StoreState {
    pub state: ListingState,
    pub boosts: HashMap<Uuid, Boost>,
    pub refuse_create: bool,
}

#[derive(Default)]
pub struct FakeStore {
    state: Mutex<StoreState>,
}

impl FakeStore {
    pub fn state(&self) -> MutexGuard<'_, StoreState> {
        self.state.lock().unwrap()
    }

    pub fn boost(&self, id: Uuid) -> Boost {
        self.state().boosts[&id].clone()
    }
}

#[async_trait]
impl Store for FakeStore {
    async fn listing(&self, _: Uuid, _: Uuid) -> Result<ListingState, Error> {
        Ok(self.state().state)
    }

    async fn create(&self, boost: &Boost) -> Result<(), Error> {
        let mut state = self.state();
        if state.refuse_create {
            return Err(Error::AlreadyBoosted);
        }
        state.boosts.insert(boost.id, boost.clone());
        Ok(())
    }

    async fn active_for_host(
        &self,
        host_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Vec<Boost>, Error> {
        Ok(self
            .state()
            .boosts
            .values()
            .filter(|boost| {
                boost.host_id == host_id && boost.status == STATUS_ACTIVE && boost.ends_at > now
            })
            .cloned()
            .collect())
    }

    async fn get(&self, _: Uuid, id: Uuid) -> Result<Option<Boost>, Error> {
        Ok(self.state().boosts.get(&id).cloned())
    }

    async fn set_auto_renew(
        &self,
        _: Uuid,
        listing_id: Uuid,
        auto_renew: bool,
        _: DateTime<Utc>,
    ) -> Result<Boost, Error> {
        let mut state = self.state();
        let boost = state
            .boosts
            .values_mut()
            .find(|boost| boost.listing_id == listing_id && boost.status == STATUS_ACTIVE)
            .ok_or(Error::NoBoost)?;
        boost.auto_renew = auto_renew;
        Ok(boost.clone())
    }

    async fn extend(
        &self,
        seen: &Boost,
        ends_at: DateTime<Utc>,
        intent: &str,
    ) -> Result<(), Error> {
        if let Some(boost) = self.state().boosts.get_mut(&seen.id)
            && boost.status == STATUS_ACTIVE
            && boost.periods_paid == seen.periods_paid
        {
            boost.ends_at = ends_at;
            boost.payment_intent_id = intent.to_owned();
            boost.periods_paid += 1;
        }
        Ok(())
    }

    async fn end(&self, seen: &Boost) -> Result<(), Error> {
        if let Some(boost) = self.state().boosts.get_mut(&seen.id)
            && boost.periods_paid == seen.periods_paid
        {
            boost.status = STATUS_ENDED.to_owned();
        }
        Ok(())
    }

    async fn due(&self, _: i64) -> Result<Vec<DueBoost>, Error> {
        Ok(self
            .state()
            .boosts
            .values()
            .filter(|boost| boost.status == STATUS_ACTIVE && boost.ends_at <= Utc::now())
            .map(|boost| DueBoost {
                id: boost.id,
                host_id: boost.host_id,
            })
            .collect())
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ChargeFails {
    Declined,
    Unavailable,
    Unknown,
}

#[derive(Default)]
pub struct ChargerState {
    pub has_card: bool,
    pub held: bool,
    pub fails: Option<ChargeFails>,
    pub amounts: Vec<i64>,
    pub references: Vec<String>,
    pub refunded: Vec<String>,
}

#[derive(Default)]
pub struct FakeCharger {
    state: Mutex<ChargerState>,
}

impl FakeCharger {
    pub fn with_card() -> Arc<Self> {
        let charger = Self::default();
        charger.state().has_card = true;
        Arc::new(charger)
    }

    pub fn state(&self) -> MutexGuard<'_, ChargerState> {
        self.state.lock().unwrap()
    }
}

#[async_trait]
impl Charger for FakeCharger {
    async fn charge_once(&self, charge: &OneOffCharge) -> Result<String, host_billing::Error> {
        let mut state = self.state();
        state.references.push(charge.reference.clone());
        match state.fails {
            Some(ChargeFails::Declined) => Err(host_billing::Error::CardNeedsAnotherStep),
            Some(ChargeFails::Unavailable) => {
                Err(host_billing::Error::Other("try again later".to_owned()))
            }
            Some(ChargeFails::Unknown) => Err(host_billing::Error::outcome_unknown("timeout")),
            None => {
                state.amounts.push(charge.amount_cents);
                Ok(format!("pi_{}", charge.reference))
            }
        }
    }

    async fn refund_once(&self, intent: &str, _: &str) -> Result<(), host_billing::Error> {
        self.state().refunded.push(intent.to_owned());
        Ok(())
    }

    async fn has_card(&self, _: Uuid) -> Result<bool, host_billing::Error> {
        Ok(self.state().has_card)
    }

    async fn on_hold(&self, _: Uuid) -> Result<bool, host_billing::Error> {
        Ok(self.state().held)
    }
}

pub struct Fixture {
    pub service: Service,
    pub store: Arc<FakeStore>,
    pub charger: Arc<FakeCharger>,
    pub host_id: Uuid,
    pub listing_id: Uuid,
}

impl Fixture {
    pub async fn purchase(&self, tier: &str, auto_renew: bool) -> Result<Boost, Error> {
        self.service
            .purchase(self.host_id, self.listing_id, tier, auto_renew)
            .await
    }
}

pub fn ready() -> Fixture {
    let host_id = Uuid::new_v4();
    let store = Arc::new(FakeStore::default());
    store.state().state = ListingState {
        host_id,
        published: true,
    };
    let charger = FakeCharger::with_card();
    Fixture {
        service: Service::new(store.clone(), charger.clone()),
        store,
        charger,
        host_id,
        listing_id: Uuid::new_v4(),
    }
}

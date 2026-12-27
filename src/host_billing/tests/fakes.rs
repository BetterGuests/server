use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;
use uuid::Uuid;

use super::super::*;

#[derive(Default)]
pub struct StoreState {
    pub account: Option<Account>,
    pub charges: HashMap<Uuid, Charge>,
    pub claimed: HashSet<Uuid>,
    pub refunds: HashSet<Uuid>,
}

#[derive(Default)]
pub struct FakeStore {
    state: Mutex<StoreState>,
}

impl FakeStore {
    pub fn state(&self) -> MutexGuard<'_, StoreState> {
        self.state.lock().unwrap()
    }

    pub fn expire_claims(&self) {
        self.state().claimed.clear();
    }

    pub fn charge_of(&self, booking_id: Uuid) -> Charge {
        self.state()
            .charges
            .get(&booking_id)
            .cloned()
            .unwrap_or_default()
    }

    pub fn host_with_card(&self) -> Uuid {
        let host_id = Uuid::new_v4();
        self.state().account = Some(Account {
            host_id,
            stripe_customer_id: "cus_1".to_owned(),
            payment_method_id: "pm_1".to_owned(),
            ..Account::default()
        });
        host_id
    }
}

#[async_trait]
impl Store for FakeStore {
    async fn account(&self, _: Uuid) -> Result<Option<Account>, Error> {
        Ok(self.state().account.clone())
    }

    async fn save_customer(&self, host_id: Uuid, customer_id: &str) -> Result<Account, Error> {
        let account = Account {
            host_id,
            stripe_customer_id: customer_id.to_owned(),
            ..Account::default()
        };
        self.state().account = Some(account.clone());
        Ok(account)
    }

    async fn account_for(&self, host_id: Uuid, _: ChargeFor) -> Result<Option<Account>, Error> {
        self.account(host_id).await
    }

    async fn cards(&self, _: Uuid) -> Result<Vec<SavedCard>, Error> {
        Ok(Vec::new())
    }

    async fn listing_cards(&self, _: Uuid) -> Result<BTreeMap<Uuid, Uuid>, Error> {
        Ok(BTreeMap::new())
    }

    async fn make_default(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        Err(Error::CardNotFound)
    }

    async fn remove_card(&self, _: Uuid, _: Uuid) -> Result<String, Error> {
        Err(Error::CardNotFound)
    }

    async fn choose_listing_card(&self, _: Uuid, _: Uuid, _: Option<Uuid>) -> Result<(), Error> {
        Err(Error::ListingNotFound)
    }

    async fn save_card(
        &self,
        _: Uuid,
        setup: &CardSetup,
        _: bool,
    ) -> Result<Option<String>, Error> {
        let mut state = self.state();
        let account = state.account.as_mut().expect("a customer");
        account.payment_method_id = setup.payment_method_id.clone();
        account.card = setup.card.clone();
        Ok(None)
    }

    async fn charge(&self, _: Uuid, booking_id: Uuid) -> Result<Option<Charge>, Error> {
        let state = self.state();
        Ok(state.charges.get(&booking_id).cloned().map(|mut charge| {
            charge.claimed = state.claimed.contains(&booking_id);
            charge
        }))
    }

    async fn claim_charge(&self, charge: &Charge) -> Result<bool, Error> {
        let mut state = self.state();
        let claimed = state.claimed.contains(&charge.booking_id);
        if state
            .charges
            .get(&charge.booking_id)
            .is_some_and(|existing| {
                existing.status != STATUS_FAILED
                    || existing.attempts != charge.attempts - 1
                    || claimed
            })
        {
            return Ok(false);
        }
        let mut charge = charge.clone();
        charge.status = STATUS_FAILED.to_owned();
        state.claimed.insert(charge.booking_id);
        state.charges.insert(charge.booking_id, charge);
        Ok(true)
    }

    async fn settle_charge(&self, charge: &Charge) -> Result<bool, Error> {
        let mut state = self.state();
        let settles = state
            .charges
            .get(&charge.booking_id)
            .is_some_and(|existing| {
                existing.status == STATUS_FAILED && existing.attempts == charge.attempts
            });
        if settles {
            state.charges.insert(charge.booking_id, charge.clone());
            state.claimed.remove(&charge.booking_id);
        }
        Ok(settles)
    }

    async fn mark_reversed(&self, charge: &Charge) -> Result<bool, Error> {
        let mut state = self.state();
        let Some(existing) = state.charges.get_mut(&charge.booking_id) else {
            return Ok(false);
        };
        if existing.status != charge.status
            || existing.payment_intent_id != charge.payment_intent_id
        {
            return Ok(false);
        }
        existing.status = STATUS_REVERSED.to_owned();
        state.refunds.insert(charge.booking_id);
        Ok(true)
    }

    async fn finish_refund(&self, charge: &Charge) -> Result<(), Error> {
        self.state().refunds.remove(&charge.booking_id);
        Ok(())
    }

    async fn due_refunds(&self, _: i64, _: Duration) -> Result<Vec<FailedCharge>, Error> {
        let state = self.state();
        Ok(state
            .refunds
            .iter()
            .map(|booking_id| FailedCharge {
                booking_id: *booking_id,
                host_id: state.charges[booking_id].host_id,
            })
            .collect())
    }

    async fn on_hold(&self, _: Uuid) -> Result<bool, Error> {
        Ok(self
            .state()
            .charges
            .values()
            .any(|charge| charge.status == STATUS_FAILED))
    }

    async fn failed_charges(
        &self,
        _: i64,
        _: Duration,
        only_host: Option<Uuid>,
    ) -> Result<Vec<FailedCharge>, Error> {
        Ok(self
            .state()
            .charges
            .values()
            .filter(|charge| {
                charge.status == STATUS_FAILED
                    && only_host.is_none_or(|host| host == charge.host_id)
            })
            .map(|charge| FailedCharge {
                booking_id: charge.booking_id,
                host_id: charge.host_id,
            })
            .collect())
    }
}

pub enum DuringCharge {
    Reverse(Service, Uuid, Uuid),
    RetryHost(Service, Uuid),
    Wait {
        started: Arc<Notify>,
        release: Arc<Notify>,
    },
}

#[derive(Default)]
pub struct GatewayState {
    pub customer_id: String,
    pub setup: CardSetup,
    pub charge_error: Option<&'static str>,
    pub charges: Vec<String>,
    pub amounts: Vec<i64>,
    pub charged_cards: Vec<String>,
    pub declined_card: String,
    pub detached: Vec<String>,
    pub refunded: Vec<String>,
    pub refund_keys: Vec<String>,
    pub setup_secret: String,
    pub lose_reply: bool,
    pub find_error: Option<&'static str>,
    pub still_processing: bool,
    pub refund_error: Option<&'static str>,
    pub during_charge: Option<DuringCharge>,
    pub taken: HashMap<Uuid, String>,
}

#[derive(Default)]
pub struct FakeGateway {
    state: Mutex<GatewayState>,
}

impl FakeGateway {
    pub fn state(&self) -> MutexGuard<'_, GatewayState> {
        self.state.lock().unwrap()
    }

    fn record(&self, account: &Account, key: &str, amount_cents: i64) -> Result<FeeResult, Error> {
        let mut state = self.state();
        if let Some(message) = state.charge_error {
            return Err(Error::Other(message.to_owned()));
        }
        if !state.declined_card.is_empty() && state.declined_card == account.payment_method_id {
            return Err(Error::Other("card declined".to_owned()));
        }
        state.charges.push(key.to_owned());
        state.charged_cards.push(account.payment_method_id.clone());
        state.amounts.push(amount_cents);
        Ok(FeeResult {
            payment_intent_id: format!("pi_{key}"),
        })
    }
}

#[async_trait]
impl Gateway for FakeGateway {
    async fn find_fee(&self, _: &Account, charge: &Charge) -> Result<Option<FeeResult>, Error> {
        let state = self.state();
        if state.still_processing {
            return Err(Error::outcome_unknown("processing"));
        }
        if let Some(message) = state.find_error {
            return Err(Error::Other(message.to_owned()));
        }
        Ok(state.taken.get(&charge.booking_id).map(|intent| FeeResult {
            payment_intent_id: intent.clone(),
        }))
    }

    async fn create_customer(&self, _: Uuid) -> Result<String, Error> {
        Ok(self.state().customer_id.clone())
    }

    async fn create_setup_intent(&self, _: &str) -> Result<String, Error> {
        Ok(self.state().setup_secret.clone())
    }

    async fn detach_card(&self, payment_method_id: &str) -> Result<(), Error> {
        self.state().detached.push(payment_method_id.to_owned());
        Ok(())
    }

    async fn completed_setup(&self, _: &str) -> Result<CardSetup, Error> {
        Ok(self.state().setup.clone())
    }

    async fn charge_fee(
        &self,
        account: &Account,
        charge: &Charge,
        key: &str,
    ) -> Result<FeeResult, Error> {
        let during = self.state().during_charge.take();
        match during {
            Some(DuringCharge::Reverse(service, host_id, booking_id)) => {
                service.reverse(host_id, booking_id).await?;
            }
            Some(DuringCharge::RetryHost(service, host_id)) => {
                service.retry_host(host_id, PayWith::ListingCard).await
            }
            Some(DuringCharge::Wait { started, release }) => {
                started.notify_one();
                release.notified().await;
            }
            None => {}
        }
        let result = self.record(account, key, charge.amount_cents)?;
        let mut state = self.state();
        state
            .taken
            .insert(charge.booking_id, result.payment_intent_id.clone());
        if state.lose_reply {
            return Err(Error::outcome_unknown("connection reset"));
        }
        Ok(result)
    }

    async fn charge_once(
        &self,
        account: &Account,
        charge: &OneOffCharge,
        key: &str,
    ) -> Result<FeeResult, Error> {
        self.record(account, key, charge.amount_cents)
    }

    async fn refund(&self, intent_id: &str, key: &str) -> Result<(), Error> {
        let mut state = self.state();
        if let Some(message) = state.refund_error {
            return Err(Error::Other(message.to_owned()));
        }
        state.refunded.push(intent_id.to_owned());
        state.refund_keys.push(key.to_owned());
        Ok(())
    }
}

pub struct Fixture {
    pub store: Arc<FakeStore>,
    pub gateway: Arc<FakeGateway>,
    pub service: Service,
}

pub fn fixture() -> Fixture {
    let store = Arc::new(FakeStore::default());
    let gateway = Arc::new(FakeGateway::default());
    let service = Service::new(store.clone(), gateway.clone());
    Fixture {
        store,
        gateway,
        service,
    }
}

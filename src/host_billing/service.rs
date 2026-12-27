use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tracing::Instrument;
use uuid::Uuid;

use super::{ChargeFor, Error, Gateway, OneOffCharge, PayWith, SetupSession, Store, Summary};

pub(super) const STRIPE_TIMEOUT: Duration = Duration::from_secs(20);
const MONEY_TIMEOUT: Duration = Duration::from_secs(50);
const DEADLINE_EXCEEDED: &str = "context deadline exceeded";

pub(super) async fn detached<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    tokio::spawn(work.in_current_span())
        .await
        .unwrap_or_else(|failure| Err(Error::Other(failure.to_string())))
}

pub(super) async fn finish_even_if_caller_leaves<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    detached(async move {
        tokio::time::timeout(MONEY_TIMEOUT, work)
            .await
            .unwrap_or_else(|_| Err(Error::Other(DEADLINE_EXCEEDED.to_owned())))
    })
    .await
}

pub(super) async fn within_stripe_timeout<T>(
    work: impl Future<Output = Result<T, Error>>,
    expired: impl FnOnce(&'static str) -> Error,
) -> Result<T, Error> {
    tokio::time::timeout(STRIPE_TIMEOUT, work)
        .await
        .unwrap_or_else(|_| Err(expired(DEADLINE_EXCEEDED)))
}

#[derive(Clone)]
pub struct Service {
    pub(super) store: Arc<dyn Store>,
    pub(super) gateway: Arc<dyn Gateway>,
}

impl Service {
    pub fn new(store: Arc<dyn Store>, gateway: Arc<dyn Gateway>) -> Self {
        Self { store, gateway }
    }

    pub async fn summary(&self, host_id: Uuid) -> Result<Summary, Error> {
        let account = self.store.account(host_id).await?;
        let on_hold = self.store.on_hold(host_id).await?;
        let card = account
            .filter(|account| !account.payment_method_id.is_empty())
            .map(|account| account.card);
        Ok(Summary {
            has_card: card.is_some(),
            card,
            on_hold,
            cards: self.store.cards(host_id).await?,
            listing_cards: self.store.listing_cards(host_id).await?,
        })
    }

    pub async fn has_card(&self, host_id: Uuid) -> Result<bool, Error> {
        let account = self.store.account(host_id).await?;
        Ok(account.is_some_and(|account| !account.payment_method_id.is_empty()))
    }

    pub async fn on_hold(&self, host_id: Uuid) -> Result<bool, Error> {
        self.store.on_hold(host_id).await
    }

    pub async fn start_card_setup(&self, host_id: Uuid) -> Result<SetupSession, Error> {
        let account = match self.store.account(host_id).await? {
            Some(account) => account,
            None => {
                let customer_id = self.gateway.create_customer(host_id).await?;
                self.store.save_customer(host_id, &customer_id).await?
            }
        };
        let client_secret = self
            .gateway
            .create_setup_intent(&account.stripe_customer_id)
            .await?;
        Ok(SetupSession { client_secret })
    }

    pub async fn finish_card_setup(
        &self,
        host_id: Uuid,
        setup_intent_id: &str,
        make_default: bool,
    ) -> Result<Summary, Error> {
        let account = self
            .store
            .account(host_id)
            .await?
            .ok_or(Error::SetupMismatch)?;
        let setup = self.gateway.completed_setup(setup_intent_id).await?;
        if setup.customer_id != account.stripe_customer_id {
            return Err(Error::SetupMismatch);
        }
        let replaced = self.store.save_card(host_id, &setup, make_default).await?;
        if let Some(replaced) = replaced {
            self.detach(&replaced).await;
        }
        let pay_with = if make_default {
            PayWith::DefaultCard
        } else {
            PayWith::ListingCard
        };
        self.retry_host(host_id, pay_with).await;
        self.summary(host_id).await
    }

    pub async fn make_default(&self, host_id: Uuid, card_id: Uuid) -> Result<Summary, Error> {
        self.store.make_default(host_id, card_id).await?;
        self.retry_host(host_id, PayWith::DefaultCard).await;
        self.summary(host_id).await
    }

    pub async fn remove_card(&self, host_id: Uuid, card_id: Uuid) -> Result<Summary, Error> {
        let removed = self.store.remove_card(host_id, card_id).await?;
        self.detach(&removed).await;
        self.summary(host_id).await
    }

    pub async fn choose_listing_card(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        card_id: Option<Uuid>,
    ) -> Result<Summary, Error> {
        self.store
            .choose_listing_card(host_id, listing_id, card_id)
            .await?;
        self.retry_host(host_id, PayWith::ListingCard).await;
        self.summary(host_id).await
    }

    async fn detach(&self, payment_method_id: &str) {
        let detached =
            within_stripe_timeout(self.gateway.detach_card(payment_method_id), |cause| {
                Error::Other(format!("stripe detach card: {cause}"))
            })
            .await;
        if let Err(error) = detached {
            tracing::error!(error = %error, "A removed card is still saved at Stripe");
        }
    }

    pub async fn charge_once(&self, charge: &OneOffCharge) -> Result<String, Error> {
        let account = self
            .store
            .account_for(charge.host_id, ChargeFor::Listing(charge.listing_id))
            .await?
            .filter(|account| !account.payment_method_id.is_empty())
            .ok_or(Error::NoCard)?;
        let gateway = self.gateway.clone();
        let charge = charge.clone();
        detached(async move {
            let key = format!("one-off-{}", charge.reference);
            let result =
                within_stripe_timeout(gateway.charge_once(&account, &charge, &key), |cause| {
                    Error::charge_outcome_unknown("stripe charge host", cause)
                })
                .await?;
            Ok(result.payment_intent_id)
        })
        .await
    }

    pub async fn refund_once(&self, payment_intent_id: &str, reference: &str) -> Result<(), Error> {
        let gateway = self.gateway.clone();
        let payment_intent_id = payment_intent_id.to_owned();
        let key = format!("one-off-refund-{reference}");
        detached(async move {
            within_stripe_timeout(gateway.refund(&payment_intent_id, &key), |cause| {
                Error::Other(format!("stripe refund host fee: {cause}"))
            })
            .await
        })
        .await
    }
}

#[async_trait::async_trait]
impl crate::listings::HostCards for Service {
    async fn has_card(&self, host_id: Uuid) -> Result<bool, crate::listings::BoxError> {
        Ok(Service::has_card(self, host_id).await?)
    }

    async fn on_hold(&self, host_id: Uuid) -> Result<bool, crate::listings::BoxError> {
        Ok(Service::on_hold(self, host_id).await?)
    }
}

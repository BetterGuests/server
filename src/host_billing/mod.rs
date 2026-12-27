mod fees;
mod http;
mod service;
mod store;
mod stripe;

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

pub use crate::stripe_api::StripeFailure;
pub use http::{
    choose_listing_card, finish_setup, make_default, remove_card, start_setup, summary,
};
pub use service::Service;
pub use store::PostgresStore;
pub use stripe::StripeGateway;

pub const STATUS_CHARGED: &str = "charged";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_REVERSED: &str = "reversed";

const OUTCOME_UNKNOWN: &str = "stripe did not say whether the card was charged";

const CARD_ERROR_STATUS: u16 = 402;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the card was not saved, try again")]
    SetupNotComplete,
    #[error("that card setup belongs to another account")]
    SetupMismatch,
    #[error("add a card to continue")]
    NoCard,
    #[error("we could not find that card")]
    CardNotFound,
    #[error("listing not found")]
    ListingNotFound,
    #[error("keep at least one card on file, make another card the default first")]
    DefaultCard,
    #[error("the card needs another step before it can be charged")]
    CardNeedsAnotherStep,
    #[error("{0}")]
    OutcomeUnknown(String),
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

impl Error {
    pub fn outcome_unknown(cause: impl std::fmt::Display) -> Self {
        Self::OutcomeUnknown(format!("{OUTCOME_UNKNOWN}: {cause}"))
    }

    pub(crate) fn charge_outcome_unknown(action: &str, cause: impl std::fmt::Display) -> Self {
        Self::OutcomeUnknown(format!("{action}: {OUTCOME_UNKNOWN}: {cause}"))
    }

    pub fn is_outcome_unknown(&self) -> bool {
        matches!(self, Self::OutcomeUnknown(_))
    }

    pub fn is_card_refusal(&self) -> bool {
        match self {
            Self::NoCard | Self::CardNeedsAnotherStep => true,
            Self::Stripe {
                failure: StripeFailure::Api(error),
                ..
            } => error.status == CARD_ERROR_STATUS,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Card {
    pub brand: String,
    pub last4: String,
    pub exp_month: i64,
    pub exp_year: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    pub host_id: Uuid,
    pub stripe_customer_id: String,
    pub payment_method_id: String,
    pub card: Card,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SavedCard {
    pub id: Uuid,
    #[serde(flatten)]
    pub card: Card,
    pub is_default: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeFor {
    Booking(Uuid),
    Listing(Uuid),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PayWith {
    ListingCard,
    DefaultCard,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub has_card: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub card: Option<Card>,
    pub on_hold: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cards: Vec<SavedCard>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub listing_cards: BTreeMap<Uuid, Uuid>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SetupSession {
    pub client_secret: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Charge {
    pub booking_id: Uuid,
    pub host_id: Uuid,
    pub base_cents: i64,
    pub amount_cents: i64,
    pub currency: String,
    pub status: String,
    pub payment_intent_id: String,
    pub failure_reason: String,
    pub attempts: i64,
    pub claimed: bool,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailedCharge {
    pub booking_id: Uuid,
    pub host_id: Uuid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CardSetup {
    pub customer_id: String,
    pub payment_method_id: String,
    pub fingerprint: String,
    pub card: Card,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FeeResult {
    pub payment_intent_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OneOffCharge {
    pub host_id: Uuid,
    pub listing_id: Uuid,
    pub amount_cents: i64,
    pub currency: String,
    pub description: String,
    pub reference: String,
}

#[async_trait]
pub trait Gateway: Send + Sync {
    async fn charge_once(
        &self,
        account: &Account,
        charge: &OneOffCharge,
        idempotency_key: &str,
    ) -> Result<FeeResult, Error>;
    async fn create_customer(&self, host_id: Uuid) -> Result<String, Error>;
    async fn create_setup_intent(&self, customer_id: &str) -> Result<String, Error>;
    async fn completed_setup(&self, setup_intent_id: &str) -> Result<CardSetup, Error>;
    async fn detach_card(&self, payment_method_id: &str) -> Result<(), Error>;
    async fn charge_fee(
        &self,
        account: &Account,
        charge: &Charge,
        idempotency_key: &str,
    ) -> Result<FeeResult, Error>;
    async fn find_fee(
        &self,
        account: &Account,
        charge: &Charge,
    ) -> Result<Option<FeeResult>, Error>;
    async fn refund(&self, payment_intent_id: &str, idempotency_key: &str) -> Result<(), Error>;
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn account(&self, host_id: Uuid) -> Result<Option<Account>, Error>;
    async fn save_customer(&self, host_id: Uuid, customer_id: &str) -> Result<Account, Error>;
    async fn account_for(
        &self,
        host_id: Uuid,
        purpose: ChargeFor,
    ) -> Result<Option<Account>, Error>;
    async fn cards(&self, host_id: Uuid) -> Result<Vec<SavedCard>, Error>;
    async fn listing_cards(&self, host_id: Uuid) -> Result<BTreeMap<Uuid, Uuid>, Error>;
    async fn save_card(
        &self,
        host_id: Uuid,
        setup: &CardSetup,
        make_default: bool,
    ) -> Result<Option<String>, Error>;
    async fn make_default(&self, host_id: Uuid, card_id: Uuid) -> Result<(), Error>;
    async fn remove_card(&self, host_id: Uuid, card_id: Uuid) -> Result<String, Error>;
    async fn choose_listing_card(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        card_id: Option<Uuid>,
    ) -> Result<(), Error>;
    async fn charge(&self, host_id: Uuid, booking_id: Uuid) -> Result<Option<Charge>, Error>;
    async fn claim_charge(&self, charge: &Charge) -> Result<bool, Error>;
    async fn settle_charge(&self, charge: &Charge) -> Result<bool, Error>;
    async fn mark_reversed(&self, charge: &Charge) -> Result<bool, Error>;
    async fn finish_refund(&self, charge: &Charge) -> Result<(), Error>;
    async fn due_refunds(&self, limit: i64, min_age: Duration) -> Result<Vec<FailedCharge>, Error>;
    async fn on_hold(&self, host_id: Uuid) -> Result<bool, Error>;
    async fn failed_charges(
        &self,
        limit: i64,
        min_age: Duration,
        only_host: Option<Uuid>,
    ) -> Result<Vec<FailedCharge>, Error>;
}

#[async_trait]
pub trait HostFeeReverser: Send + Sync {
    async fn reverse(&self, host_id: Uuid, booking_id: Uuid) -> Result<(), Error>;
}

#[cfg(test)]
pub(crate) mod tests;

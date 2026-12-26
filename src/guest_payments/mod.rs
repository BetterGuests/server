mod events;
mod service;
mod steps;
mod store;
mod stripe;

use uuid::Uuid;

pub use crate::stripe_api::StripeFailure;
pub use service::Service;
pub use store::PostgresStore;
pub use stripe::StripeGateway;

pub(crate) use service::finish_even_if_caller_leaves;
pub(crate) use store::{Held, failed, leased};
pub(crate) use stripe::{booking_of, required, text, unreadable, within};

use crate::fees;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("this payment is being worked on, try again in a moment")]
    Busy,
    #[error("the payment moved on while it was being changed")]
    MovedOn,
    #[error("{action}: {failure}")]
    Stripe {
        action: &'static str,
        failure: StripeFailure,
    },
    #[error("{action}: Stripe took too long")]
    TimedOut { action: &'static str },
    #[error("{action}: {source}")]
    Database {
        action: &'static str,
        source: sqlx::Error,
    },
    #[error("{0}")]
    Other(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaymentStatus {
    AwaitingCard,
    Held,
    Capturing,
    Paid,
    Releasing,
    Released,
    Failed,
}

impl PaymentStatus {
    const ALL: [Self; 7] = [
        Self::AwaitingCard,
        Self::Held,
        Self::Capturing,
        Self::Paid,
        Self::Releasing,
        Self::Released,
        Self::Failed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AwaitingCard => "awaiting_card",
            Self::Held => "held",
            Self::Capturing => "capturing",
            Self::Paid => "paid",
            Self::Releasing => "releasing",
            Self::Released => "released",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checkout {
    pub booking_id: Uuid,
    pub amount_cents: i64,
    pub fee_cents: i64,
    pub destination_account: String,
    pub description: String,
}

pub trait PaymentSettler: Send + Sync {
    fn settle_soon(&self, booking_ids: Vec<Uuid>);
}

pub fn fee_on(kept_cents: i64) -> i64 {
    fees::host_booking_fee(kept_cents).min(kept_cents.max(0))
}

#[cfg(test)]
pub(crate) mod tests;

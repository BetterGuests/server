mod events;
mod http;
mod service;
mod steps;
mod store;
mod stripe;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use uuid::Uuid;

pub use crate::guest_payments::Error;
pub use http::{bank_details, one, overview};
pub use service::Service;
pub use store::PostgresStore;
pub use stripe::StripeGateway;

use crate::web;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayoutStatus {
    Waiting,
    Sending,
    Sent,
    Paid,
    Failed,
}

impl PayoutStatus {
    const ALL: [Self; 5] = [
        Self::Waiting,
        Self::Sending,
        Self::Sent,
        Self::Paid,
        Self::Failed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Paid => "paid",
            Self::Failed => "failed",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitingFor {
    Clearing,
    Shortfall,
    Refund,
    Dispute,
    Bank,
    Stripe,
}

impl WaitingFor {
    const ALL: [Self; 6] = [
        Self::Clearing,
        Self::Shortfall,
        Self::Refund,
        Self::Dispute,
        Self::Bank,
        Self::Stripe,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clearing => "clearing",
            Self::Shortfall => "shortfall",
            Self::Refund => "refund",
            Self::Dispute => "dispute",
            Self::Bank => "bank",
            Self::Stripe => "stripe",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|reason| reason.as_str() == value)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HostSees {
    Scheduled,
    Preparing,
    Clearing,
    Paused,
    FixBank,
    FixAccount,
    Checking,
    Sent,
    Paid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostPayout {
    pub booking_id: Uuid,
    pub listing_title: String,
    pub starts_on: NaiveDate,
    pub ends_on: NaiveDate,
    pub time_zone: String,
    pub stay_cents: i64,
    pub fee_cents: i64,
    pub payout_cents: i64,
    pub currency: &'static str,
    pub state: HostSees,
    #[serde(serialize_with = "web::rfc3339")]
    pub due_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub sent_at: Option<DateTime<Utc>>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub paid_at: Option<DateTime<Utc>>,
}

#[cfg(test)]
mod tests;

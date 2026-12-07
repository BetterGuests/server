mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::BoxError;
use crate::realtime::RealtimeService;
use crate::web;

pub use crate::user_map::AdminChecker;
pub use http::{create_ban, lift_ban, list_bans};
pub use service::BanService;
pub use store::PostgresBanStore;

pub const MAX_REASON_RUNES: usize = 500;
const LIST_LIMIT: i64 = 100;
const MAX_REQUEST_BODY_BYTES: usize = 8 << 10;
const PAUSE_REASON: &str = "Account suspended";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Ban {
    pub id: Uuid,
    pub account_id: Uuid,
    pub name: String,
    pub reason: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub banned_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub lifted_at: Option<DateTime<Utc>>,
    pub bookings: Vec<Booking>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Booking {
    pub id: Uuid,
    pub listing_title: String,
    pub banned_is_host: bool,
    pub starts_on: String,
    pub ends_on: String,
    pub status: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Request {
    #[serde(deserialize_with = "web::null_as_default")]
    pub account_id: Uuid,
    #[serde(deserialize_with = "web::null_as_default")]
    pub reason: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("give a reason of 500 characters or fewer")]
    InvalidBan,
    #[error("you cannot ban yourself or another admin")]
    CannotBanAdmin,
    #[error("we could not find that account")]
    AccountNotFound,
    #[error("this account is already banned")]
    AlreadyBanned,
    #[error("that ban is not active")]
    BanNotFound,
    #[error("not found")]
    NotAdmin,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
    #[error("{0}: {1}")]
    Failed(&'static str, #[source] BoxError),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn ban(
        &self,
        admin_id: Uuid,
        ban_id: Uuid,
        request: &Request,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn lift(&self, admin_id: Uuid, ban_id: Uuid, at: DateTime<Utc>) -> Result<(), Error>;
    async fn list(&self, admin_id: Uuid, limit: i64) -> Result<Vec<Ban>, Error>;
}

pub trait Disconnector: Send + Sync {
    fn disconnect(&self, account_id: Uuid);
}

impl Disconnector for RealtimeService {
    fn disconnect(&self, account_id: Uuid) {
        RealtimeService::disconnect(self, account_id);
    }
}

#[cfg(test)]
mod tests;

mod changes;
mod http;
mod store;

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::web;

pub use changes::{Changes, NightChange, Payload, read_changes};
pub use http::{
    changes, connect, connections, disconnect, mapping_details, release, test_connection,
};
pub use store::PostgresStore;

pub const API_KEY_VARIABLE: &str = "CHANNEX_API_KEY";
const MINIMUM_KEY_BYTES: usize = 32;
const CODE_ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 25;
const CODE_GROUP_LENGTH: usize = 5;
const ROOM_TYPE_ID: &str = "entire-listing";
const RATE_PLAN_ID: &str = "standard-rate";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    #[default]
    Waiting,
    Connected,
    Disconnected,
}

#[derive(Clone, Default, PartialEq, Eq, Serialize)]
pub struct Connection {
    pub listing_id: Uuid,
    pub status: Status,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub code: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub tested_at: Option<DateTime<Utc>>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub last_update_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub problem: String,
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Connection")
            .field("listing_id", &self.listing_id)
            .field("status", &self.status)
            .field("code", &"[redacted]")
            .field("last_update_at", &self.last_update_at)
            .field("problem", &self.problem)
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub listing_id: Uuid,
    pub title: String,
    pub max_guests: i32,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("this listing is not connected")]
    NotConnected,
    #[error("disconnect this listing first")]
    StillConnected,
    #[error("unknown hotel code")]
    UnknownCode,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn connections(&self, host_id: Uuid) -> Result<Vec<Connection>, Error>;
    async fn connect(&self, host_id: Uuid, listing_id: Uuid, code: &str) -> Result<(), Error>;
    async fn disconnect(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
    async fn release(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
    async fn place(&self, code: &str, tested: bool) -> Result<Place, Error>;
    async fn apply(&self, code: &str, changes: &Changes, today: NaiveDate) -> Result<(), Error>;
}

pub struct Service {
    store: Arc<dyn Store>,
    api_key: String,
}

pub fn key_from(raw: &str) -> Result<Option<String>, String> {
    let key = raw.trim();
    if key.is_empty() {
        return Ok(None);
    }
    if key.len() < MINIMUM_KEY_BYTES {
        return Err(format!(
            "{API_KEY_VARIABLE} must be at least {MINIMUM_KEY_BYTES} characters"
        ));
    }
    Ok(Some(key.to_owned()))
}

// 256 divides evenly by the 32 letters, so every letter is equally likely.
fn new_code() -> String {
    let letters: Vec<char> = rand::random::<[u8; CODE_LENGTH]>()
        .iter()
        .map(|byte| char::from(CODE_ALPHABET[usize::from(*byte) % CODE_ALPHABET.len()]))
        .collect();
    let groups: Vec<String> = letters
        .chunks(CODE_GROUP_LENGTH)
        .map(|group| group.iter().collect())
        .collect();
    format!("BG-{}", groups.join("-"))
}

impl Service {
    pub fn new(store: Arc<dyn Store>, api_key: String) -> Self {
        Self { store, api_key }
    }

    fn accepts(&self, key: &[u8]) -> bool {
        bool::from(self.api_key.as_bytes().ct_eq(key))
    }

    pub async fn connection(&self, host_id: Uuid, listing_id: Uuid) -> Result<Connection, Error> {
        self.store
            .connections(host_id)
            .await?
            .into_iter()
            .find(|connection| connection.listing_id == listing_id)
            .ok_or(Error::NotConnected)
    }

    // Connecting again replaces the code, so a leaked one stops working.
    pub async fn connect(&self, host_id: Uuid, listing_id: Uuid) -> Result<Connection, Error> {
        self.store.connect(host_id, listing_id, &new_code()).await?;
        self.connection(host_id, listing_id).await
    }
}

#[cfg(test)]
mod tests;

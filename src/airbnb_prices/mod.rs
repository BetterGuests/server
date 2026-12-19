mod http;
mod store;

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::web;

pub use http::{get, put, remove};
pub use store::{PostgresStore, save_with};

pub const MAX_CENTS: i64 = 10_000_000;
pub const MAX_GUEST_FEE_BPS: i64 = 3_000;
const ROOM_ID_DIGITS: usize = 30;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AirbnbPrice {
    #[serde(deserialize_with = "web::null_as_default")]
    pub url: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub nightly_cents: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub cleaning_cents: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    pub guest_fee_bps: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("listing not found")]
    ListingNotFound,
    #[error("paste the Airbnb listing link, it looks like airbnb.com/rooms/12345")]
    InvalidUrl,
    #[error("enter prices from $0 to $100,000")]
    InvalidAmount,
    #[error("the Airbnb guest fee must be from 0 to 30 percent")]
    InvalidGuestFee,
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

pub fn room_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let without_scheme = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"))
        .unwrap_or(trimmed);
    let (host, path) = without_scheme.split_once('/')?;
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = host.strip_prefix("m.").unwrap_or(host);
    let tld = host.strip_prefix("airbnb.")?;
    let mut labels = tld.split('.');
    let first = labels.next().unwrap_or_default();
    let second = labels.next();
    let letters = |label: &str, range: std::ops::RangeInclusive<usize>| {
        range.contains(&label.len()) && label.bytes().all(|b| b.is_ascii_lowercase())
    };
    let valid_tld = labels.next().is_none()
        && letters(first, 2..=3)
        && second.is_none_or(|label| letters(label, 2..=2));
    if !valid_tld {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let room = path.strip_prefix("rooms/")?.trim_end_matches('/');
    let room = room.strip_prefix("plus/").unwrap_or(room);
    let valid_room = !room.is_empty()
        && room.len() <= ROOM_ID_DIGITS
        && room.bytes().all(|b| b.is_ascii_digit());
    valid_room.then(|| format!("https://www.airbnb.com/rooms/{room}"))
}

pub fn validated(price: &AirbnbPrice) -> Result<AirbnbPrice, Error> {
    let url = room_url(&price.url).ok_or(Error::InvalidUrl)?;
    let amounts = [price.nightly_cents, price.cleaning_cents];
    if amounts.iter().any(|cents| !(0..=MAX_CENTS).contains(cents)) || price.nightly_cents == 0 {
        return Err(Error::InvalidAmount);
    }
    if !(0..=MAX_GUEST_FEE_BPS).contains(&price.guest_fee_bps) {
        return Err(Error::InvalidGuestFee);
    }
    Ok(AirbnbPrice {
        url,
        ..price.clone()
    })
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn find(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<AirbnbPrice>, Error>;
    async fn save(&self, host_id: Uuid, listing_id: Uuid, price: &AirbnbPrice)
    -> Result<(), Error>;
    async fn remove(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
}

pub struct Service {
    store: Arc<dyn Store>,
}

impl Service {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self { store }
    }

    pub async fn find(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<AirbnbPrice>, Error> {
        self.store.find(host_id, listing_id).await
    }

    pub async fn save(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        price: &AirbnbPrice,
    ) -> Result<AirbnbPrice, Error> {
        let clean = validated(price)?;
        self.store.save(host_id, listing_id, &clean).await?;
        Ok(clean)
    }

    pub async fn remove(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        self.store.remove(host_id, listing_id).await
    }
}

#[cfg(test)]
mod tests;

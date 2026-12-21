use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, Utc};
use serde::Deserialize;
use uuid::Uuid;

use super::super::signed_hooks::{self, Rejection};
use super::client::STAGING_ADDRESS;
use super::{ChannelManager, ChannelProperty, ChannelStore, Error, Listings, Revision};

pub const SELLING_DAYS: u64 = 365;
const FEED_EVERY: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, PartialEq, Eq)]
pub struct Settings {
    pub address: String,
    pub api_key: String,
    pub webhook_secret: String,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Settings")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("CHANNEX_API_KEY and CHANNEX_WEBHOOK_SECRET must be set together")]
    HalfConfigured,
    #[error("CHANNEX_API_URL must be an https address")]
    UnsafeAddress,
}

pub fn settings_from_lookup(
    lookup: impl Fn(&str) -> String,
) -> Result<Option<Settings>, ConfigError> {
    let api_key = lookup("CHANNEX_API_KEY").trim().to_owned();
    let webhook_secret = lookup("CHANNEX_WEBHOOK_SECRET").trim().to_owned();
    match (api_key.is_empty(), webhook_secret.is_empty()) {
        (true, true) => return Ok(None),
        (false, false) => {}
        _ => return Err(ConfigError::HalfConfigured),
    }
    let address = match lookup("CHANNEX_API_URL").trim() {
        "" => STAGING_ADDRESS.to_owned(),
        given if given.starts_with("https://") => given.trim_end_matches('/').to_owned(),
        _ => return Err(ConfigError::UnsafeAddress),
    };
    Ok(Some(Settings {
        address,
        api_key,
        webhook_secret,
    }))
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct BookingPayload {
    revision_id: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Message {
    event: String,
    payload: serde_json::Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Recorded,
    Ignored,
    Rejected(Rejection),
    Unreadable,
    Failed,
}

pub struct ChannelService {
    manager: Arc<dyn ChannelManager>,
    store: Arc<dyn ChannelStore>,
    listings: Arc<dyn Listings>,
    webhook_secret: Vec<u8>,
    now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl ChannelService {
    pub fn new(
        manager: Arc<dyn ChannelManager>,
        store: Arc<dyn ChannelStore>,
        listings: Arc<dyn Listings>,
        webhook_secret: &str,
    ) -> Self {
        Self {
            manager,
            store,
            listings,
            webhook_secret: webhook_secret.as_bytes().to_vec(),
            now: Box::new(Utc::now),
        }
    }

    pub fn set_clock(&mut self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        self.now = Box::new(now);
    }

    fn selling_window(&self) -> (NaiveDate, NaiveDate) {
        let today = (self.now)().date_naive();
        let last = today
            .checked_add_days(Days::new(SELLING_DAYS - 1))
            .unwrap_or(today);
        (today, last)
    }

    pub async fn connected(&self, host_id: Uuid, listing_id: Uuid) -> Result<bool, Error> {
        Ok(self
            .store
            .property_for(host_id, listing_id)
            .await?
            .is_some())
    }

    pub async fn connect(&self, host_id: Uuid, listing_id: Uuid) -> Result<ChannelProperty, Error> {
        let listing = self.listings.facts(host_id, listing_id).await?;
        if listing.nightly_cents <= 0 {
            return Err(Error::PriceMissing);
        }
        let property = match self.store.property_for(host_id, listing_id).await? {
            Some(property) => property,
            None => {
                let property_id = self.manager.create_property(&listing).await?;
                let room_type_id = self
                    .manager
                    .create_room_type(&property_id, &listing)
                    .await?;
                let rate_plan_id = self
                    .manager
                    .create_rate_plan(&property_id, &room_type_id, &listing)
                    .await?;
                let property = ChannelProperty {
                    property_id,
                    room_type_id,
                    rate_plan_id,
                };
                self.store.link(host_id, listing_id, &property).await?;
                property
            }
        };
        let (from, to) = self.selling_window();
        self.manager
            .set_rate(&property, from, to, listing.nightly_cents)
            .await?;
        self.manager
            .set_availability(&property, from, to, 1)
            .await?;
        Ok(property)
    }

    pub async fn set_open(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        from: NaiveDate,
        to: NaiveDate,
        open: bool,
    ) -> Result<bool, Error> {
        let Some(property) = self.store.property_for(host_id, listing_id).await? else {
            return Ok(false);
        };
        self.manager
            .set_availability(&property, from, to, i64::from(open))
            .await?;
        Ok(true)
    }

    async fn take(&self, revision: &Revision) -> Result<bool, Error> {
        if !self.store.record(revision).await? {
            tracing::warn!(
                property = %revision.property_id,
                revision = %revision.id,
                "booking for a property that no listing is linked to"
            );
            return Ok(false);
        }
        self.manager.acknowledge(&revision.id).await?;
        Ok(true)
    }

    pub async fn pull(&self, revision_id: &str) -> Result<bool, Error> {
        let revision = self.manager.revision(revision_id).await?;
        self.take(&revision).await
    }

    pub async fn sync_feed(&self) -> Result<usize, Error> {
        let mut taken = 0;
        for revision in self.manager.unacknowledged().await? {
            if self.take(&revision).await? {
                taken += 1;
            }
        }
        Ok(taken)
    }

    pub async fn run(&self) {
        let mut every = tokio::time::interval(FEED_EVERY);
        loop {
            every.tick().await;
            if let Err(error) = self.sync_feed().await {
                tracing::warn!(%error, "channel manager booking feed");
            }
        }
    }

    pub async fn receive<'a>(
        &self,
        timestamp: &str,
        signatures: impl IntoIterator<Item = &'a str>,
        body: &[u8],
    ) -> Delivery {
        if let Err(rejection) = signed_hooks::verify(
            &self.webhook_secret,
            timestamp,
            signatures,
            body,
            (self.now)(),
        ) {
            return Delivery::Rejected(rejection);
        }
        let Ok(message) = serde_json::from_slice::<Message>(body) else {
            return Delivery::Unreadable;
        };
        if message.event != "booking" {
            return Delivery::Ignored;
        }
        let Ok(payload) = serde_json::from_value::<BookingPayload>(message.payload) else {
            return Delivery::Unreadable;
        };
        if payload.revision_id.is_empty() {
            return Delivery::Unreadable;
        }
        match self.pull(&payload.revision_id).await {
            Ok(true) => Delivery::Recorded,
            Ok(false) => Delivery::Ignored,
            Err(error) => {
                tracing::warn!(%error, "pull channel manager booking");
                Delivery::Failed
            }
        }
    }
}

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

use super::super::signed_hooks::{self, Rejection};
use super::client::STAGING_ADDRESS;
use super::{
    ChannelManager, ChannelProperty, ChannelStore, ClaimedCalendar, Error, Feed, Night, Revision,
};

const SYNC_EVERY: Duration = Duration::from_secs(15);
const CALENDARS_AT_ONCE: usize = 5;
const CALENDARS_PER_CHECK: usize = 100;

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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    pub everything: bool,
    pub properties: HashSet<String>,
}

impl Held {
    fn covers(&self, property_id: &str) -> bool {
        self.everything || self.properties.contains(property_id)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Intake {
    pub taken: usize,
    pub held: Held,
}

pub struct ChannelService {
    manager: Arc<dyn ChannelManager>,
    store: Arc<dyn ChannelStore>,
    webhook_secret: Vec<u8>,
    reported: Mutex<HashSet<String>>,
    now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl ChannelService {
    pub fn new(
        manager: Arc<dyn ChannelManager>,
        store: Arc<dyn ChannelStore>,
        webhook_secret: &str,
    ) -> Self {
        Self {
            manager,
            store,
            webhook_secret: webhook_secret.as_bytes().to_vec(),
            reported: Mutex::default(),
            now: Box::new(Utc::now),
        }
    }

    pub fn set_clock(&mut self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        self.now = Box::new(now);
    }

    pub async fn connected(&self, host_id: Uuid, listing_id: Uuid) -> Result<bool, Error> {
        Ok(self
            .store
            .property_for(host_id, listing_id)
            .await?
            .is_some())
    }

    pub async fn connect(&self, host_id: Uuid, listing_id: Uuid) -> Result<ChannelProperty, Error> {
        let listing = self.store.facts(host_id, listing_id).await?;
        if listing.managed_elsewhere {
            return Err(Error::ManagedElsewhere);
        }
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
        let held = self.sync_feed().await.held;
        if let Some(calendar) = self.store.claim_calendar(listing_id).await? {
            self.deliver(&calendar, &held).await?;
        }
        Ok(property)
    }

    async fn deliver(&self, calendar: &ClaimedCalendar, held: &Held) -> Result<(), Error> {
        let only_close = calendar.held || held.covers(&calendar.property.property_id);
        let nights: Vec<Night> = calendar
            .nights
            .iter()
            .filter(|night| !(only_close && night.sellable))
            .copied()
            .collect();
        let availability = self
            .manager
            .set_availability(&calendar.property, &nights)
            .await;
        let rates = self
            .manager
            .set_rates(&calendar.property, &calendar.nights)
            .await;
        let sent = availability.and(rates);
        self.store
            .finish_calendar(calendar, sent.is_ok() && !only_close)
            .await?;
        sent
    }

    pub async fn sync(&self) -> Result<usize, Error> {
        let mut sent = 0;
        let mut held = self.sync_feed().await.held;
        let mut read_at = Instant::now();
        if held.everything {
            tracing::error!(
                "no open nights are being sent, because bookings from other sites may be missing"
            );
        }
        loop {
            let claimed = self
                .store
                .claim_changed_calendars(CALENDARS_AT_ONCE, CALENDARS_PER_CHECK)
                .await?;
            sent += claimed.changed.len();
            futures_util::future::join_all(claimed.changed.iter().map(async |calendar| {
                if let Err(error) = self.deliver(calendar, &held).await {
                    tracing::warn!(
                        listing = %calendar.listing_id,
                        %error,
                        "send calendar to the channel manager"
                    );
                }
            }))
            .await;
            if claimed.changed.len() < CALENDARS_AT_ONCE && claimed.checked < CALENDARS_PER_CHECK {
                return Ok(sent);
            }
            if !held.everything || read_at.elapsed() >= SYNC_EVERY {
                held = self.sync_feed().await.held;
                read_at = Instant::now();
            }
        }
    }

    fn first_report(&self, revision_id: &str) -> bool {
        self.reported
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(revision_id.to_owned())
    }

    async fn hold(&self, held: &mut Held, property_id: String, revision_id: &str) {
        if let Err(error) = self.store.hold(&property_id, revision_id).await {
            tracing::error!(property = %property_id, revision = %revision_id, %error, "hold a place closed");
        }
        held.properties.insert(property_id);
    }

    fn report_unlinked(&self, revision: &Revision) {
        if self.first_report(&revision.id) {
            tracing::warn!(
                property = %revision.property_id,
                revision = %revision.id,
                "booking for a property that no listing is linked to"
            );
        }
    }

    pub async fn pull(&self, revision_id: &str) -> Result<bool, Error> {
        let revision = self.manager.revision(revision_id).await?;
        if !self.store.record(&revision).await? {
            self.report_unlinked(&revision);
            return Ok(false);
        }
        self.manager.acknowledge(&revision.id).await?;
        Ok(true)
    }

    pub async fn sync_feed(&self) -> Intake {
        let feed = match self.manager.unacknowledged().await {
            Ok(feed) => feed,
            Err(error) => {
                tracing::warn!(%error, "channel manager booking feed");
                Feed::default()
            }
        };
        let mut intake = Intake {
            taken: 0,
            held: Held {
                everything: !feed.complete,
                properties: HashSet::new(),
            },
        };
        for unreadable in feed.unreadable {
            if self.first_report(&unreadable.revision_id) {
                tracing::error!(
                    revision = %unreadable.revision_id,
                    property = %unreadable.property_id,
                    "a booking from another site could not be read, so its place is only being closed"
                );
            }
            intake.held.everything |= unreadable.property_id.is_empty();
            self.hold(
                &mut intake.held,
                unreadable.property_id,
                &unreadable.revision_id,
            )
            .await;
        }
        for revision in feed.revisions {
            match self.store.record(&revision).await {
                Ok(true) => {
                    intake.taken += 1;
                    if let Err(error) = self.manager.acknowledge(&revision.id).await {
                        tracing::warn!(revision = %revision.id, %error, "acknowledge booking");
                    }
                }
                Ok(false) => self.report_unlinked(&revision),
                Err(error) => {
                    tracing::error!(revision = %revision.id, %error, "save booking from another site");
                    self.hold(&mut intake.held, revision.property_id, &revision.id)
                        .await;
                }
            }
        }
        intake
    }

    pub async fn run(&self) {
        let mut every = tokio::time::interval(SYNC_EVERY);
        every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            every.tick().await;
            if let Err(error) = self.sync().await {
                tracing::warn!(%error, "channel manager calendars");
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

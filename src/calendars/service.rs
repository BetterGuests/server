use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, NaiveDate, Utc};
use futures_util::StreamExt;
use futures_util::future::BoxFuture;
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use super::ical::{parse_busy_ranges, write_calendar};
use super::{
    DueFeed, Error, Feed, Fetcher, MAX_ADDRESS_LENGTH, MAX_FEEDS_PER_LISTING, MAX_NAME_LENGTH,
    Manager, Overview, PARALLEL_SYNCS, Range, SWEEP_INTERVAL, SWEEP_TIMEOUT, SYNC_BATCH,
    SYNC_INTERVAL, Store, TOKEN_BYTES, WESTERNMOST_OFFSET,
};
use crate::bookings::CalendarSyncer;

pub struct CalendarService {
    pub(super) store: Arc<dyn Store>,
    fetcher: Arc<dyn Fetcher>,
    pub(super) now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

fn new_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; TOKEN_BYTES]>())
}

impl CalendarService {
    pub fn new(store: Arc<dyn Store>, fetcher: Arc<dyn Fetcher>) -> Self {
        Self {
            store,
            fetcher,
            now: Arc::new(Utc::now),
        }
    }

    pub(super) fn today(&self) -> NaiveDate {
        ((self.now)() + WESTERNMOST_OFFSET).date_naive()
    }

    pub async fn overview(&self, host_id: Uuid, listing_id: Uuid) -> Result<Overview, Error> {
        self.store
            .overview(host_id, listing_id, &new_token(), self.today())
            .await
    }

    pub async fn add_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        name: &str,
        address: &str,
    ) -> Result<Overview, Error> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME_LENGTH {
            return Err(Error::InvalidName);
        }
        let address = clean_address(address)?;
        let current = self.overview(host_id, listing_id).await?;
        if current.feeds.len() >= MAX_FEEDS_PER_LISTING {
            return Err(Error::TooManyFeeds);
        }
        if address.contains(&current.export_token) {
            return Err(Error::OwnCalendar);
        }
        let blocks = self.read(&address).await?;
        let feed = Feed {
            id: Uuid::new_v4(),
            name: name.to_owned(),
            url: address,
            ..Feed::default()
        };
        self.store
            .add_feed(host_id, listing_id, &feed, &blocks, (self.now)())
            .await?;
        self.overview(host_id, listing_id).await
    }

    async fn read(&self, address: &str) -> Result<Vec<Range>, Error> {
        let data = self.fetcher.fetch(address).await?;
        parse_busy_ranges(&data, self.today())
    }

    pub async fn refresh(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<Overview, Error> {
        let feed = self.store.feed(host_id, listing_id, feed_id).await?;
        self.sync(DueFeed {
            id: feed.id,
            listing_id,
            host_id,
            url: feed.url,
        })
        .await?;
        self.overview(host_id, listing_id).await
    }

    pub async fn sync_listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let overview = self.overview(host_id, listing_id).await?;
        let due = overview
            .feeds
            .into_iter()
            .map(|feed| DueFeed {
                id: feed.id,
                listing_id,
                host_id,
                url: feed.url,
            })
            .collect();
        self.sync_all(due).await
    }

    async fn sync_all(&self, due: Vec<DueFeed>) -> Result<(), Error> {
        let syncs: Vec<BoxFuture<'_, Result<(), Error>>> = due
            .into_iter()
            .map(|feed| Box::pin(self.sync(feed)) as BoxFuture<'_, _>)
            .collect();
        let mut finished = futures_util::stream::iter(syncs).buffer_unordered(PARALLEL_SYNCS);
        let mut outcome = Ok(());
        while let Some(result) = finished.next().await {
            outcome = outcome.and(result);
        }
        outcome
    }

    async fn sync(&self, due: DueFeed) -> Result<(), Error> {
        match self.read(&due.url).await {
            Ok(blocks) => self.store.replace_blocks(&due, &blocks, (self.now)()).await,
            Err(error) => {
                self.store
                    .record_failure(&due, &reason_for(&error), (self.now)())
                    .await
            }
        }
    }

    pub async fn remove_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<Overview, Error> {
        self.store.remove_feed(host_id, listing_id, feed_id).await?;
        self.overview(host_id, listing_id).await
    }

    pub async fn reset_link(&self, host_id: Uuid, listing_id: Uuid) -> Result<Overview, Error> {
        self.overview(host_id, listing_id).await?;
        self.store
            .replace_token(host_id, listing_id, &new_token())
            .await?;
        self.overview(host_id, listing_id).await
    }

    pub async fn export(&self, token: &str) -> Result<Vec<u8>, Error> {
        let reservations = self.store.export(token, self.today()).await?;
        Ok(write_calendar(&reservations))
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval(SWEEP_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            match tokio::time::timeout(SWEEP_TIMEOUT, self.sweep()).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => tracing::error!(%error, "Calendar sync"),
                Err(_) => {
                    tracing::error!(error = "context deadline exceeded", "Calendar sync");
                }
            }
        }
    }

    pub async fn sweep(&self) -> Result<(), Error> {
        loop {
            let due = self
                .store
                .claim_due((self.now)() - SYNC_INTERVAL, SYNC_BATCH)
                .await?;
            let claimed = due.len();
            self.sync_all(due).await?;
            if claimed < SYNC_BATCH as usize {
                return Ok(());
            }
        }
    }
}

fn reason_for(error: &Error) -> String {
    match error {
        Error::NotACalendar | Error::TooLarge | Error::InvalidAddress => error.to_string(),
        _ => Error::Unreachable.to_string(),
    }
}

pub(super) fn clean_address(address: &str) -> Result<String, Error> {
    let address = address.trim();
    let address = match address.strip_prefix("webcal://") {
        Some(rest) => format!("https://{rest}"),
        None => address.to_owned(),
    };
    if address.len() > MAX_ADDRESS_LENGTH || !is_https_address(&address) {
        return Err(Error::InvalidAddress);
    }
    Ok(address)
}

fn is_https_address(address: &str) -> bool {
    if address.bytes().any(|byte| byte.is_ascii_control()) {
        return false;
    }
    let (address, fragment) = address.split_once('#').unwrap_or((address, ""));
    let Some((scheme, rest)) = address.split_once("://") else {
        return false;
    };
    let rest = rest.split('?').next().unwrap_or_default();
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    scheme.eq_ignore_ascii_case("https")
        && is_host(authority)
        && has_valid_escapes(path)
        && has_valid_escapes(fragment)
}

fn is_host(authority: &str) -> bool {
    let bracketed = authority.starts_with('[');
    let port = if bracketed {
        let Some((_, after)) = authority.rsplit_once(']') else {
            return false;
        };
        if after.is_empty() {
            None
        } else {
            let Some(port) = after.strip_prefix(':') else {
                return false;
            };
            Some(port)
        }
    } else {
        if authority.matches(':').count() > 1 {
            return false;
        }
        authority.split_once(':').map(|(_, port)| port)
    };
    let allowed = |character: char| {
        !character.is_ascii()
            || character.is_ascii_alphanumeric()
            || "-_.~!$&'()*+,;=:[]<>\"%".contains(character)
    };
    let escapes_allowed = authority.split('%').skip(1).all(|escape| {
        let mut digits = escape.chars();
        match (digits.next(), digits.next()) {
            (Some(high), Some(low)) if high.is_ascii_hexdigit() && low.is_ascii_hexdigit() => {
                high.to_digit(16).is_some_and(|value| value >= 8)
                    || (bracketed && escape.starts_with("25"))
            }
            _ => false,
        }
    });
    !authority.is_empty()
        && authority.chars().all(allowed)
        && port.is_none_or(|port| port.bytes().all(|byte| byte.is_ascii_digit()))
        && escapes_allowed
}

fn has_valid_escapes(text: &str) -> bool {
    text.split('%').skip(1).all(|escape| {
        escape.len() >= 2 && escape.bytes().take(2).all(|byte| byte.is_ascii_hexdigit())
    })
}

#[async_trait]
impl Manager for CalendarService {
    async fn overview(&self, host_id: Uuid, listing_id: Uuid) -> Result<Overview, Error> {
        CalendarService::overview(self, host_id, listing_id).await
    }

    async fn add_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        name: &str,
        address: &str,
    ) -> Result<Overview, Error> {
        CalendarService::add_feed(self, host_id, listing_id, name, address).await
    }

    async fn refresh(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<Overview, Error> {
        CalendarService::refresh(self, host_id, listing_id, feed_id).await
    }

    async fn remove_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<Overview, Error> {
        CalendarService::remove_feed(self, host_id, listing_id, feed_id).await
    }

    async fn reset_link(&self, host_id: Uuid, listing_id: Uuid) -> Result<Overview, Error> {
        CalendarService::reset_link(self, host_id, listing_id).await
    }

    async fn block(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        starts_on: &str,
        ends_on: &str,
    ) -> Result<Overview, Error> {
        CalendarService::block(self, host_id, listing_id, starts_on, ends_on).await
    }

    async fn unblock(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        block_id: Uuid,
    ) -> Result<Overview, Error> {
        CalendarService::unblock(self, host_id, listing_id, block_id).await
    }

    async fn export(&self, token: &str) -> Result<Vec<u8>, Error> {
        CalendarService::export(self, token).await
    }
}

#[async_trait]
impl CalendarSyncer for CalendarService {
    async fn sync_listing(&self, host_id: Uuid, listing_id: Uuid) -> anyhow::Result<()> {
        Ok(CalendarService::sync_listing(self, host_id, listing_id).await?)
    }
}

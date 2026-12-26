use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use chrono::{Days, NaiveDate, Utc};
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use super::client::DOLLARS;
use super::{ClaimedPlace, DateRange, Error, Link, Night, Place};
use crate::pricing::{self, Change, Dates, MAX_NIGHTLY_CENTS, MIN_NIGHTLY_CENTS, Rate};
use crate::stays;

const NIGHTS_ASKED_FOR: u64 = 366;
const NIGHTS_DECIDED: usize = 730;
const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(60);
const LONGEST_SYNC: Duration = Duration::from_secs(75);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Synced {
    UpToDate,
    PlaceInactive,
    NotClaimed,
}

pub struct Syncer {
    link: Arc<Link>,
    prices: Arc<dyn pricing::Store>,
}

fn price_of(night: &Night) -> Option<i64> {
    night
        .price_cents
        .filter(|price| (MIN_NIGHTLY_CENTS..=MAX_NIGHTLY_CENTS).contains(price))
}

fn price_changes(nights: &[Night], held: &[Rate]) -> Vec<Change> {
    let held: HashMap<&str, &Rate> = held.iter().map(|rate| (rate.date.as_str(), rate)).collect();
    let mut changes: Vec<Change> = Vec::new();
    for night in nights {
        let Some(price) = price_of(night) else {
            continue;
        };
        let current = held.get(night.date.to_string().as_str());
        if current.and_then(|rate| rate.price_cents) == Some(price) {
            continue;
        }
        let minimum_nights = current.and_then(|rate| rate.minimum_nights);
        let next_day = night.date + Days::new(1);
        match changes.last_mut() {
            Some(run)
                if run.dates.to == night.date
                    && run.price_cents == Some(price)
                    && run.minimum_nights == minimum_nights =>
            {
                run.dates.to = next_day;
            }
            _ => changes.push(Change {
                dates: Dates {
                    from: night.date,
                    to: next_day,
                },
                price_cents: Some(price),
                minimum_nights,
            }),
        }
    }
    changes
}

fn closed_ranges(first_night: NaiveDate, nights: &[Night], own: &[DateRange]) -> Vec<DateRange> {
    let open: HashSet<NaiveDate> = nights
        .iter()
        .filter(|night| night.available && price_of(night).is_some())
        .map(|night| night.date)
        .collect();
    let is_ours = |night: NaiveDate| {
        own.iter()
            .any(|stay| stay.starts_on <= night && night < stay.ends_on)
    };
    let mut closed: Vec<DateRange> = Vec::new();
    for night in first_night.iter_days().take(NIGHTS_DECIDED) {
        if open.contains(&night) || is_ours(night) {
            continue;
        }
        let next_day = night + Days::new(1);
        match closed.last_mut() {
            Some(range) if range.ends_on == night => range.ends_on = next_day,
            _ => closed.push(DateRange {
                starts_on: night,
                ends_on: next_day,
            }),
        }
    }
    closed
}

pub(super) fn stops_every_place(error: &Error) -> bool {
    matches!(
        error,
        Error::RateLimited { .. } | Error::KeyRefused | Error::CallCapReached { .. }
    )
}

impl Syncer {
    pub fn new(link: Arc<Link>, prices: Arc<dyn pricing::Store>) -> Self {
        Self { link, prices }
    }

    pub async fn link_place(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        place_id: i64,
    ) -> Result<Place, Error> {
        if !self.link.settings.on_for(host_id) {
            return Err(Error::HostNotOn);
        }
        let place = self
            .link
            .client
            .active_properties()
            .await?
            .into_iter()
            .find(|place| place.id == place_id)
            .ok_or(Error::NotFound)?;
        if !place.active {
            return Err(Error::ListingInactive);
        }
        if place.currency != DOLLARS {
            return Err(Error::NotInDollars);
        }
        let connected = self.link.client.is_connected(place_id).await?;
        self.link
            .store
            .link_place(host_id, listing_id, place_id, connected)
            .await?;
        self.sync_listing(listing_id).await?;
        Ok(place)
    }

    pub async fn sync_listing(&self, listing_id: Uuid) -> Result<Synced, Error> {
        match self.link.store.claim_place(listing_id).await? {
            Some(place) => self.sync(&place).await,
            None => Ok(Synced::NotClaimed),
        }
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval(LOOK_FOR_WORK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.sweep().await {
                tracing::error!(%error, "Repull sync");
            }
        }
    }

    pub async fn sweep(&self) -> Result<(), Error> {
        let not_checked_since = Utc::now() - self.link.settings.sync_every;
        loop {
            let claimed = self
                .link
                .store
                .claim_due_places(not_checked_since, 1)
                .await?;
            let Some(place) = claimed.first() else {
                return Ok(());
            };
            let listing_id = place.listing_id;
            match self.sync(place).await {
                Ok(Synced::PlaceInactive) => {
                    tracing::warn!(%listing_id, "Closed a place that is inactive at Repull");
                }
                Ok(_) => {}
                Err(error) if stops_every_place(&error) => return Err(error),
                Err(error) => tracing::error!(%listing_id, %error, "Sync a Repull place"),
            }
        }
    }

    async fn sync(&self, place: &ClaimedPlace) -> Result<Synced, Error> {
        let outcome = tokio::time::timeout(LONGEST_SYNC, self.bring_in(place))
            .await
            .unwrap_or(Err(Error::TookTooLong));
        if let Err(error) = &outcome
            && !matches!(error, Error::MovedOn)
            && let Err(unsaved) = self
                .link
                .store
                .record_sync_failure(place, &error.to_string())
                .await
        {
            tracing::error!(listing_id = %place.listing_id, error = %unsaved, "Record a failed Repull sync");
        }
        outcome
    }

    async fn bring_in(&self, place: &ClaimedPlace) -> Result<Synced, Error> {
        if !self.link.settings.on_for(place.host_id) {
            return Err(Error::HostNotOn);
        }
        let time_zone = self
            .prices
            .time_zone(place.host_id, place.listing_id)
            .await?;
        let first_night = stays::date_in(Utc::now(), &time_zone).map_err(pricing::Error::from)?;
        let after_last = first_night + Days::new(NIGHTS_ASKED_FOR);
        let answer = self
            .link
            .client
            .availability(place.place_id, first_night, after_last - Days::new(1))
            .await;
        let own_stays = self.link.store.own_stays(place.listing_id).await?;
        let mut nights = match answer {
            Err(Error::ListingInactive) => {
                let closed = closed_ranges(first_night, &[], &own_stays);
                self.link.store.close_inactive_place(place, &closed).await?;
                return Ok(Synced::PlaceInactive);
            }
            answer => answer?,
        };
        nights.retain(|night| (first_night..after_last).contains(&night.date));
        nights.sort_unstable_by_key(|night| night.date);
        self.bring_in_prices(place, &nights, first_night, after_last)
            .await?;
        let closed = closed_ranges(first_night, &nights, &own_stays);
        self.link.store.replace_blocks(place, &closed).await?;
        Ok(Synced::UpToDate)
    }

    async fn bring_in_prices(
        &self,
        place: &ClaimedPlace,
        nights: &[Night],
        from: NaiveDate,
        to: NaiveDate,
    ) -> Result<(), Error> {
        let held = self
            .prices
            .rates(place.host_id, place.listing_id, Dates { from, to })
            .await?;
        for change in price_changes(nights, &held.rates) {
            self.prices
                .set_rates(place.host_id, place.listing_id, change)
                .await?;
        }
        Ok(())
    }
}

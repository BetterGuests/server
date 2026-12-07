use std::sync::Arc;
use std::time::Duration;

use tokio::time::{MissedTickBehavior, interval};

use super::{Error, ListingPurgeStore};

pub const DEFAULT_PURGE_DAYS: i64 = 180;
pub const MINIMUM_PURGE_DAYS: i64 = 30;
const PURGE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
pub(super) const PURGE_BATCH: i64 = 50;
const PURGE_DAYS_SETTING: &str = "LISTING_PURGE_DAYS";

pub fn purge_days_from(lookup: impl Fn(&str) -> String) -> Result<i64, String> {
    let value = lookup(PURGE_DAYS_SETTING);
    let value = value.trim();
    if value.is_empty() {
        return Ok(DEFAULT_PURGE_DAYS);
    }
    value
        .parse()
        .ok()
        .filter(|days| *days >= MINIMUM_PURGE_DAYS)
        .ok_or_else(|| {
            format!(
                "{PURGE_DAYS_SETTING} must be a whole number of days, at least {MINIMUM_PURGE_DAYS}"
            )
        })
}

pub struct PurgeJob {
    store: Arc<dyn ListingPurgeStore>,
    grace_days: i64,
}

impl PurgeJob {
    pub fn new(store: Arc<dyn ListingPurgeStore>, grace_days: i64) -> Self {
        Self { store, grace_days }
    }

    pub async fn run_once(&self) -> (i64, Result<(), Error>) {
        let mut total = 0;
        loop {
            match self
                .store
                .purge_archived(self.grace_days, PURGE_BATCH)
                .await
            {
                Ok(purged) => {
                    total += purged;
                    if purged < PURGE_BATCH {
                        return (total, Ok(()));
                    }
                }
                Err(error) => return (total, Err(error)),
            }
        }
    }

    pub async fn run(&self) {
        let mut ticker = interval(PURGE_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let (purged, outcome) = self.run_once().await;
            if let Err(error) = outcome {
                tracing::error!(%error, "Removed listing cleanup failed");
            }
            if purged > 0 {
                tracing::info!(
                    listings = purged,
                    "removed listings cleared of photos and address"
                );
            }
        }
    }
}

use std::sync::Arc;

use super::{BackfillReport, BackfillStore, Error, Locator, Move};
use crate::stays;

pub struct TimeZoneBackfillService {
    locator: Arc<dyn Locator>,
    store: Arc<dyn BackfillStore>,
}

impl TimeZoneBackfillService {
    pub fn new(locator: Arc<dyn Locator>, store: Arc<dyn BackfillStore>) -> Self {
        Self { locator, store }
    }

    pub async fn preview(&self) -> Result<BackfillReport, Error> {
        let listings = self
            .store
            .listings_on_zone(stays::DEFAULT_TIME_ZONE)
            .await?;
        let mut report = BackfillReport {
            checked: listings.len(),
            ..BackfillReport::default()
        };
        for listing in listings {
            match self.locator.zone_at(listing.latitude, listing.longitude) {
                None => report.unsupported.push(listing),
                Some(zone) if zone == stays::DEFAULT_TIME_ZONE => {}
                Some(zone) if listing.has_arrival_guide => {
                    report.host_must_check.push(Move { listing, zone });
                }
                Some(zone) => report.ready.push(Move { listing, zone }),
            }
        }
        Ok(report)
    }

    pub async fn apply(&self) -> Result<BackfillReport, Error> {
        let mut report = self.preview().await?;
        if !report.ready.is_empty() {
            report.changed = self
                .store
                .move_listings(stays::DEFAULT_TIME_ZONE, &report.ready)
                .await?;
        }
        Ok(report)
    }
}

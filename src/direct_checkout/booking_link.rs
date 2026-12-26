use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;

use super::service::{clear_guest, open_listing, refuse_unbookable_dates};
use super::{BookingLinks, Error, GuestScreening, Listings, Stay};
use crate::stays::Clock;

pub struct BookingLinkService {
    listings: Arc<dyn Listings>,
    screening: Arc<dyn GuestScreening>,
    now: Clock,
}

impl BookingLinkService {
    pub fn new(listings: Arc<dyn Listings>, screening: Arc<dyn GuestScreening>) -> Self {
        Self {
            listings,
            screening,
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }
}

#[async_trait]
impl BookingLinks for BookingLinkService {
    async fn open(&self, guest_id: Uuid, stay: Stay) -> Result<String, Error> {
        let listing = open_listing(self.listings.as_ref(), guest_id, &stay).await?;
        let booking_url = listing.booking_url.ok_or(Error::BookingLinkMissing)?;
        refuse_unbookable_dates(&stay, &listing.time_zone, (self.now)())?;
        clear_guest(
            self.screening.as_ref(),
            self.listings.as_ref(),
            guest_id,
            &stay,
        )
        .await?;
        Ok(booking_url)
    }
}

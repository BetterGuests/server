use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use uuid::Uuid;

use super::service::{clear_guest, open_listing, refuse_unbookable_dates, remember_visit};
use super::stay_link::{fills_dates, for_stay};
use super::{BookingLinks, BookingPage, Error, GuestScreening, Listings, Stay};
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
    async fn open(&self, guest_id: Uuid, stay: Stay) -> Result<BookingPage, Error> {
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
        remember_visit(self.listings.as_ref(), guest_id, &stay, None).await;
        Ok(BookingPage {
            booking_url: for_stay(&booking_url, &stay),
            fills_dates: fills_dates(&booking_url),
        })
    }
}

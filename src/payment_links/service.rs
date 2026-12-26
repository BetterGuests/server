use std::sync::Arc;

use uuid::Uuid;

use super::{BookingLink, Error, LinkSource, ListingLink, LiveCheckout, Store, link};
use crate::bookings::{self, BookingReader, Role, Status};
use crate::direct_checkout::Stay;
use crate::third_party_integrations::pms::Guests;

const ONE_ADULT: Guests = Guests {
    adults: 1,
    children: 0,
    infants: 0,
    pets: 0,
};

pub struct Service {
    store: Arc<dyn Store>,
    bookings: Arc<dyn BookingReader>,
    live: Option<Arc<dyn LiveCheckout>>,
}

impl Service {
    pub fn new(store: Arc<dyn Store>, bookings: Arc<dyn BookingReader>) -> Self {
        Self {
            store,
            bookings,
            live: None,
        }
    }

    pub fn with_live_checkout(mut self, live: Arc<dyn LiveCheckout>) -> Self {
        self.live = Some(live);
        self
    }

    async fn automatic(&self, listing_id: Uuid) -> anyhow::Result<bool> {
        match &self.live {
            Some(live) => live.offered(listing_id).await,
            None => Ok(false),
        }
    }

    async fn described(&self, listing_id: Uuid, url: String) -> Result<ListingLink, Error> {
        Ok(ListingLink {
            fills_dates: link::fills_dates(&url),
            automatic: self.automatic(listing_id).await?,
            url,
        })
    }

    pub async fn find(&self, host_id: Uuid, listing_id: Uuid) -> Result<ListingLink, Error> {
        let url = self.store.find(host_id, listing_id).await?;
        self.described(listing_id, url.unwrap_or_default()).await
    }

    pub async fn save(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        raw: &str,
    ) -> Result<ListingLink, Error> {
        let url = link::validated(raw)?;
        self.store.save(host_id, listing_id, &url).await?;
        self.described(listing_id, url).await
    }

    pub async fn remove(&self, host_id: Uuid, listing_id: Uuid) -> Result<ListingLink, Error> {
        self.store.remove(host_id, listing_id).await?;
        self.described(listing_id, String::new()).await
    }

    pub async fn for_booking(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
        guests: Option<Guests>,
    ) -> Result<BookingLink, Error> {
        let detail =
            self.bookings
                .get(guest_id, booking_id)
                .await
                .map_err(|error| match error {
                    bookings::Error::BookingNotFound => Error::BookingNotFound,
                    other => Error::Other(other.into()),
                })?;
        if detail.role != Role::Guest {
            return Err(Error::BookingNotFound);
        }
        let booking = &detail.booking;
        if booking.status != Status::Confirmed {
            return Err(Error::NotConfirmed);
        }
        if let Some(saved) = self.store.for_booking(guest_id, booking_id).await? {
            return Ok(BookingLink {
                url: link::for_stay(&saved, booking.starts_on, booking.ends_on, guests),
                source: LinkSource::Host,
                fills_dates: link::fills_dates(&saved),
                total_cents: None,
                currency: None,
            });
        }
        let Some(live) = &self.live else {
            return Err(Error::NoLink);
        };
        if !live.offered(booking.listing_id).await? {
            return Err(Error::NoLink);
        }
        let stay = Stay {
            listing_id: booking.listing_id,
            starts_on: booking.starts_on,
            ends_on: booking.ends_on,
            guests: guests.unwrap_or(ONE_ADULT),
        };
        let quote = live
            .booked_quote(detail.host_id, guest_id, stay)
            .await
            .map_err(Error::Checkout)?;
        Ok(BookingLink {
            url: quote.booking_url,
            source: LinkSource::PropertySystem,
            fills_dates: true,
            total_cents: Some(quote.total_cents),
            currency: Some(quote.currency),
        })
    }
}

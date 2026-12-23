use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Days, Utc};
use uuid::Uuid;

use super::{
    Change, Dates, DirectCheckout, Error, GuestDiscounts, GuestPayments, Manager, Quote, Rates,
    Store,
};
use crate::stays::{self, Clock};

pub const MIN_NIGHTLY_CENTS: i64 = 100;
pub const MAX_NIGHTLY_CENTS: i64 = 10_000_000;
const MAX_RANGE_NIGHTS: i64 = 366;
const FURTHEST_NIGHTS_AHEAD: u64 = 730;
const MAX_DISCOUNT_PERCENT: i64 = 100;
const PERCENT_DIVISOR: i64 = 100;
const HALF_PERCENT_STEP: i64 = PERCENT_DIVISOR / 2;

pub struct PricingService {
    store: Arc<dyn Store>,
    discounts: Option<Arc<dyn GuestDiscounts>>,
    checkout: Option<Arc<dyn DirectCheckout>>,
    guest_payments: Option<Arc<dyn GuestPayments>>,
    now: Clock,
}

impl PricingService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self::with_clock(store, Arc::new(Utc::now))
    }

    pub fn with_clock(store: Arc<dyn Store>, now: Clock) -> Self {
        Self {
            store,
            discounts: None,
            checkout: None,
            guest_payments: None,
            now,
        }
    }

    pub fn with_discounts(mut self, discounts: Arc<dyn GuestDiscounts>) -> Self {
        self.discounts = Some(discounts);
        self
    }

    pub fn with_direct_checkout(mut self, checkout: Arc<dyn DirectCheckout>) -> Self {
        self.checkout = Some(checkout);
        self
    }

    pub fn with_guest_payments(mut self, payments: Arc<dyn GuestPayments>) -> Self {
        self.guest_payments = Some(payments);
        self
    }

    pub async fn quote(&self, listing_id: Uuid, stay: Dates) -> Result<Quote, Error> {
        let quote = self.undiscounted_quote(listing_id, stay).await?;
        Ok(discounted(quote, String::new(), 0))
    }

    pub async fn quote_for_guest(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        stay: Dates,
    ) -> Result<Quote, Error> {
        let quote = self.undiscounted_quote(listing_id, stay).await?;
        let Some(discounts) = self.discounts.as_ref().filter(|_| !quote.booking_link) else {
            return Ok(discounted(quote, String::new(), 0));
        };
        let (tier, percent) = discounts.guest_discount(guest_id, listing_id).await?;
        Ok(discounted(quote, tier, percent))
    }

    async fn undiscounted_quote(&self, listing_id: Uuid, stay: Dates) -> Result<Quote, Error> {
        if !(1..=stays::MAX_NIGHTS).contains(&stay.nights()) {
            return Err(Error::InvalidDates);
        }
        let mut quote = self.store.quote(listing_id, stay).await?;
        if quote.booking_link {
            return Ok(quote);
        }
        quote.direct_checkout = self.offers_direct_checkout(listing_id).await;
        if let Some(payments) = &self.guest_payments
            && !quote.direct_checkout
        {
            quote.pays_here = payments
                .takes_payment(listing_id)
                .await
                .map_err(|error| Error::Check("check whether the place takes payment", error))?;
        }
        Ok(quote)
    }

    async fn offers_direct_checkout(&self, listing_id: Uuid) -> bool {
        let Some(checkout) = &self.checkout else {
            return false;
        };
        checkout
            .offers_direct_checkout(listing_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(%listing_id, %error, "Check direct checkout");
                false
            })
    }

    pub async fn rates(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        dates: Dates,
    ) -> Result<Rates, Error> {
        dates.valid_range()?;
        self.store.rates(host_id, listing_id, dates).await
    }

    pub async fn set_rates(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        change: Change,
    ) -> Result<Rates, Error> {
        change.dates.valid_range()?;
        if change
            .price_cents
            .is_some_and(|price| !(MIN_NIGHTLY_CENTS..=MAX_NIGHTLY_CENTS).contains(&price))
        {
            return Err(Error::InvalidPrice);
        }
        if change
            .minimum_nights
            .is_some_and(|minimum| !(1..=stays::MAX_NIGHTS).contains(&minimum))
        {
            return Err(Error::InvalidMinimum);
        }
        let time_zone = self.store.time_zone(host_id, listing_id).await?;
        let today = stays::date_in((self.now)(), &time_zone)?;
        if change.dates.from < today {
            return Err(Error::PastDates);
        }
        if today
            .checked_add_days(Days::new(FURTHEST_NIGHTS_AHEAD))
            .is_some_and(|furthest| change.dates.to > furthest)
        {
            return Err(Error::RangeTooLong);
        }
        self.store.set_rates(host_id, listing_id, change).await?;
        self.store.rates(host_id, listing_id, change.dates).await
    }
}

#[async_trait]
impl Manager for PricingService {
    async fn quote(&self, listing_id: Uuid, stay: Dates) -> Result<Quote, Error> {
        PricingService::quote(self, listing_id, stay).await
    }

    async fn quote_for_guest(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        stay: Dates,
    ) -> Result<Quote, Error> {
        PricingService::quote_for_guest(self, guest_id, listing_id, stay).await
    }

    async fn rates(&self, host_id: Uuid, listing_id: Uuid, dates: Dates) -> Result<Rates, Error> {
        PricingService::rates(self, host_id, listing_id, dates).await
    }

    async fn set_rates(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        change: Change,
    ) -> Result<Rates, Error> {
        PricingService::set_rates(self, host_id, listing_id, change).await
    }
}

pub fn discount_cents(stay_cents: i64, percent: i64) -> i64 {
    if stay_cents <= 0 || percent <= 0 {
        return 0;
    }
    let percent = percent.min(MAX_DISCOUNT_PERCENT);
    ((stay_cents * percent + HALF_PERCENT_STEP) / PERCENT_DIVISOR).min(stay_cents)
}

fn discounted(mut quote: Quote, tier: String, percent: i64) -> Quote {
    quote.stay_before_discount_cents = quote.stay_cents;
    quote.guest_tier = tier;
    quote.discount_percent = percent.clamp(0, MAX_DISCOUNT_PERCENT);
    quote.discount_cents = discount_cents(quote.stay_before_discount_cents, quote.discount_percent);
    quote.stay_cents = quote.stay_before_discount_cents - quote.discount_cents;
    quote.total_cents = quote.stay_cents;
    quote
}

impl Dates {
    pub(super) fn nights(&self) -> i64 {
        (self.to - self.from).num_days()
    }

    fn valid_range(&self) -> Result<(), Error> {
        match self.nights() {
            nights if nights < 1 => Err(Error::InvalidDates),
            nights if nights > MAX_RANGE_NIGHTS => Err(Error::RangeTooLong),
            _ => Ok(()),
        }
    }
}

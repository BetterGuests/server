use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{Days, Utc};
use tokio::time::Instant;
use uuid::Uuid;

use super::{
    CheckoutQuote, Error, GuestContacts, GuestScreening, Line, LineKind, Listings,
    MAX_GUESTS_OF_ONE_KIND, Purpose, Quotes, Stay,
};
use crate::bookings::MAX_DAYS_AHEAD;
use crate::payment_links::LiveCheckout;
use crate::pricing::DirectCheckout;
use crate::stays::{self, Clock};
use crate::third_party_integrations::pms::{
    self, GuestDetails, HostTokens, LinkedProperty, PropertyLinks, ProviderName, QuoteRequest,
    Quoter, StayQuote,
};

const QUOTE_DEADLINE: Duration = Duration::from_secs(20);

pub struct CheckoutService {
    links: Arc<dyn PropertyLinks>,
    tokens: Arc<dyn HostTokens>,
    quoter: Arc<dyn Quoter>,
    listings: Arc<dyn Listings>,
    screening: Arc<dyn GuestScreening>,
    contacts: Option<Arc<dyn GuestContacts>>,
    now: Clock,
}

impl CheckoutService {
    pub fn new(
        links: Arc<dyn PropertyLinks>,
        tokens: Arc<dyn HostTokens>,
        quoter: Arc<dyn Quoter>,
        listings: Arc<dyn Listings>,
        screening: Arc<dyn GuestScreening>,
    ) -> Self {
        Self {
            links,
            tokens,
            quoter,
            listings,
            screening,
            contacts: None,
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_contacts(mut self, contacts: Arc<dyn GuestContacts>) -> Self {
        self.contacts = Some(contacts);
        self
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    pub async fn quote(
        &self,
        guest_id: Uuid,
        stay: Stay,
        purpose: Purpose,
    ) -> Result<CheckoutQuote, Error> {
        validate(&stay)?;
        let listing = self
            .listings
            .listing(guest_id, stay.listing_id)
            .await?
            .ok_or(Error::ListingNotFound)?;
        if listing.host_id == guest_id {
            return Err(Error::OwnListing);
        }
        if !listing.open_for_booking {
            return Err(Error::ListingPaused);
        }
        let linked = self
            .hospitable_property(stay.listing_id)
            .await
            .map_err(Error::Other)?
            .filter(|linked| linked.host_id == listing.host_id)
            .ok_or(Error::ListingNotFound)?;
        let today = stays::date_in((self.now)(), &listing.time_zone)?;
        if stay.starts_on < today {
            return Err(invalid("starts_on cannot be in the past"));
        }
        if today
            .checked_add_days(Days::new(MAX_DAYS_AHEAD))
            .is_some_and(|furthest| stay.starts_on > furthest)
        {
            return Err(invalid(format!(
                "starts_on cannot be more than {MAX_DAYS_AHEAD} days ahead"
            )));
        }
        let guest = match purpose {
            Purpose::PriceView => GuestDetails::default(),
            Purpose::Reserve => self.cleared_to_reserve(guest_id, &stay).await?,
        };
        self.linked_quote(linked, &stay, guest).await
    }

    async fn quote_booked(
        &self,
        host_id: Uuid,
        guest_id: Uuid,
        stay: Stay,
    ) -> Result<CheckoutQuote, Error> {
        validate(&stay)?;
        let linked = self
            .hospitable_property(stay.listing_id)
            .await
            .map_err(Error::Other)?
            .filter(|linked| linked.host_id == host_id)
            .ok_or(Error::ListingNotFound)?;
        let guest = self.guest_details(guest_id).await;
        self.linked_quote(linked, &stay, guest).await
    }

    async fn linked_quote(
        &self,
        linked: LinkedProperty,
        stay: &Stay,
        guest: GuestDetails,
    ) -> Result<CheckoutQuote, Error> {
        let request = QuoteRequest {
            property_id: linked.property_id,
            checkin: stay.starts_on,
            checkout: stay.ends_on,
            guests: stay.guests,
            guest,
        };
        let quote = self
            .provider_quote(linked.host_id, &request)
            .await
            .map_err(|error| refused(stay.listing_id, linked.host_id, error))?;
        Ok(checkout_quote(
            quote,
            (stay.ends_on - stay.starts_on).num_days(),
        ))
    }

    async fn hospitable_property(
        &self,
        listing_id: Uuid,
    ) -> Result<Option<LinkedProperty>, pms::Error> {
        Ok(self
            .links
            .property_for(listing_id)
            .await?
            .filter(|linked| linked.provider == ProviderName::HOSPITABLE))
    }

    async fn cleared_to_reserve(&self, guest_id: Uuid, stay: &Stay) -> Result<GuestDetails, Error> {
        self.screening
            .screen(guest_id, stay.listing_id, stay.starts_on, stay.ends_on)
            .await
            .map_err(Error::Screening)?;
        if self
            .listings
            .dates_taken(stay.listing_id, stay.starts_on, stay.ends_on)
            .await?
        {
            return Err(Error::DatesUnavailable);
        }
        Ok(self.guest_details(guest_id).await)
    }

    async fn guest_details(&self, guest_id: Uuid) -> GuestDetails {
        let Some(contacts) = &self.contacts else {
            return GuestDetails::default();
        };
        match contacts.contact(guest_id).await {
            Ok(found) => GuestDetails {
                first_name: found.first_name.trim().to_owned(),
                last_name: found.last_name.trim().to_owned(),
                email: found.email.trim().to_owned(),
                phone: found.phone.trim().to_owned(),
            },
            Err(error) => {
                tracing::warn!(%error, "Look up guest contact details for checkout");
                GuestDetails::default()
            }
        }
    }

    async fn provider_quote(
        &self,
        host_id: Uuid,
        request: &QuoteRequest,
    ) -> Result<StayQuote, pms::Error> {
        let deadline = Instant::now() + QUOTE_DEADLINE;
        let provider = ProviderName::HOSPITABLE;
        let token = self
            .tokens
            .access_token(host_id, &provider, deadline)
            .await?;
        match self.quoter.quote(&token, request, deadline).await {
            Err(error) if matches!(error.kind(), pms::Error::CredentialsRefused) => {
                let renewed = self
                    .tokens
                    .renew(host_id, &provider, &token, deadline)
                    .await?;
                self.quoter.quote(&renewed, request, deadline).await
            }
            outcome => outcome,
        }
    }
}

fn invalid(detail: impl Into<String>) -> Error {
    Error::InvalidStay(detail.into())
}

fn validate(stay: &Stay) -> Result<(), Error> {
    if stay.ends_on <= stay.starts_on {
        return Err(invalid("ends_on must be after starts_on"));
    }
    if (stay.ends_on - stay.starts_on).num_days() > stays::MAX_NIGHTS {
        return Err(invalid(format!(
            "a booking cannot exceed {} nights",
            stays::MAX_NIGHTS
        )));
    }
    let guests = stay.guests;
    let counts = [guests.adults, guests.children, guests.infants, guests.pets];
    if counts
        .iter()
        .any(|count| !(0..=MAX_GUESTS_OF_ONE_KIND).contains(count))
    {
        return Err(invalid(format!(
            "guest counts must be from 0 to {MAX_GUESTS_OF_ONE_KIND}"
        )));
    }
    if guests.adults < 1 {
        return Err(invalid("at least one adult must be staying"));
    }
    Ok(())
}

fn refused(listing_id: Uuid, host_id: Uuid, error: pms::Error) -> Error {
    match error.kind() {
        pms::Error::DatesUnavailable => Error::DatesUnavailable,
        pms::Error::ProviderBusy => Error::ProviderBusy,
        pms::Error::ProviderFailed(_) => Error::ProviderFailed(error),
        pms::Error::SignInExpired
        | pms::Error::CredentialsRefused
        | pms::Error::DirectBookingRefused
        | pms::Error::UnknownProvider => {
            tracing::warn!(
                listing_id = %listing_id,
                host = %host_id,
                %error,
                "Direct checkout is unavailable for this place"
            );
            Error::DirectBookingUnavailable(error)
        }
        _ => Error::Other(error),
    }
}

fn nights_label(nights: i64) -> String {
    if nights == 1 {
        "1 night".to_owned()
    } else {
        format!("{nights} nights")
    }
}

fn checkout_quote(quote: StayQuote, nights: i64) -> CheckoutQuote {
    let charged = |kind: LineKind| {
        move |charge: pms::Charge| Line {
            kind,
            label: charge.label,
            amount_cents: charge.amount_cents,
        }
    };
    let stay = Line {
        kind: LineKind::Stay,
        label: nights_label(nights),
        amount_cents: quote.stay_cents,
    };
    let lines = std::iter::once(stay)
        .chain(quote.fees.into_iter().map(charged(LineKind::Fee)))
        .chain(quote.discounts.into_iter().map(charged(LineKind::Discount)))
        .chain(quote.taxes.into_iter().map(charged(LineKind::Tax)))
        .filter(|line| line.amount_cents != 0)
        .collect();
    CheckoutQuote {
        quote_id: quote.quote_id,
        booking_url: quote.booking_url,
        currency: quote.currency,
        lines,
        total_cents: quote.total_cents,
    }
}

#[async_trait]
impl Quotes for CheckoutService {
    async fn quote(
        &self,
        guest_id: Uuid,
        stay: Stay,
        purpose: Purpose,
    ) -> Result<CheckoutQuote, Error> {
        CheckoutService::quote(self, guest_id, stay, purpose).await
    }
}

#[async_trait]
impl DirectCheckout for CheckoutService {
    async fn offers_direct_checkout(&self, listing_id: Uuid) -> anyhow::Result<bool> {
        Ok(self.hospitable_property(listing_id).await?.is_some())
    }
}

#[async_trait]
impl LiveCheckout for CheckoutService {
    async fn offered(&self, listing_id: Uuid) -> anyhow::Result<bool> {
        self.offers_direct_checkout(listing_id).await
    }

    async fn booked_quote(
        &self,
        host_id: Uuid,
        guest_id: Uuid,
        stay: Stay,
    ) -> Result<CheckoutQuote, Error> {
        self.quote_booked(host_id, guest_id, stay).await
    }
}

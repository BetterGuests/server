use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Days, NaiveDate, Utc};
use tokio::time::Instant;
use uuid::Uuid;

use super::host_calendar::{HostCalendars, follow_the_calendar};
use super::{
    BookingEmails, CheckoutListing, CheckoutQuote, Error, GuestContacts, GuestScreening, Line,
    LineKind, Listings, MAX_GUESTS_OF_ONE_KIND, NightPrice, Purpose, Quotes, Stay,
};
use crate::bookings::MAX_DAYS_AHEAD;
use crate::pricing::DirectCheckout;
use crate::stays::{self, Clock};
use crate::third_party_integrations::pms::{
    self, GuestDetails, HostTokens, LinkedProperty, PropertyLinks, ProviderName, QuoteRequest,
    Quoter, StayQuote, nightly_prices,
};

const QUOTE_DEADLINE: Duration = Duration::from_secs(20);

pub struct CheckoutService {
    links: Arc<dyn PropertyLinks>,
    tokens: Arc<dyn HostTokens>,
    quoter: Arc<dyn Quoter>,
    listings: Arc<dyn Listings>,
    screening: Arc<dyn GuestScreening>,
    contacts: Option<Arc<dyn GuestContacts>>,
    booking_emails: Option<Arc<dyn BookingEmails>>,
    calendars: Option<Arc<HostCalendars>>,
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
            booking_emails: None,
            calendars: None,
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_contacts(mut self, contacts: Arc<dyn GuestContacts>) -> Self {
        self.contacts = Some(contacts);
        self
    }

    pub fn with_booking_emails(mut self, booking_emails: Arc<dyn BookingEmails>) -> Self {
        self.booking_emails = Some(booking_emails);
        self
    }

    pub fn with_calendars(mut self, calendars: Arc<HostCalendars>) -> Self {
        self.calendars = Some(calendars);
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
        let listing = open_listing(self.listings.as_ref(), guest_id, &stay).await?;
        let linked = self
            .hospitable_property(stay.listing_id)
            .await
            .map_err(Error::Other)?
            .filter(|linked| linked.host_id == listing.host_id)
            .ok_or(Error::ListingNotFound)?;
        refuse_unbookable_dates(&stay, &listing.time_zone, (self.now)())?;
        let mut guest = match purpose {
            Purpose::PriceView => GuestDetails::default(),
            Purpose::Reserve => self.cleared_to_reserve(guest_id, &stay).await?,
        };
        let calendar = match &self.calendars {
            Some(calendars) => calendars.days(stay.listing_id).await,
            None => None,
        };
        if let Some(days) = &calendar {
            follow_the_calendar(stay.listing_id, days, stay.starts_on, stay.ends_on)?;
        }
        let mut booking_email = None;
        if purpose == Purpose::Reserve
            && let Some(emails) = &self.booking_emails
        {
            booking_email = emails
                .address_for(guest_id, linked.host_id, &stay, &guest.email)
                .await;
            if let Some(address) = &booking_email {
                guest.email.clone_from(address);
            }
        }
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
        if purpose == Purpose::Reserve {
            remember_visit(
                self.listings.as_ref(),
                guest_id,
                &stay,
                quote.cleaning_cents(),
                Some(request.guest.email.as_str()).filter(|email| !email.is_empty()),
            )
            .await;
        }
        let nights = calendar
            .and_then(|days| nightly_prices(&days, stay.starts_on, stay.ends_on, &quote.currency))
            .unwrap_or_default();
        Ok(checkout_quote(
            quote,
            (stay.ends_on - stay.starts_on).num_days(),
            nights,
            booking_email,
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
        clear_guest(
            self.screening.as_ref(),
            self.listings.as_ref(),
            guest_id,
            stay,
        )
        .await?;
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

pub(super) async fn open_listing(
    listings: &dyn Listings,
    guest_id: Uuid,
    stay: &Stay,
) -> Result<CheckoutListing, Error> {
    validate(stay)?;
    let listing = listings
        .listing(guest_id, stay.listing_id)
        .await?
        .ok_or(Error::ListingNotFound)?;
    if listing.host_id == guest_id {
        return Err(Error::OwnListing);
    }
    if !listing.open_for_booking {
        return Err(Error::ListingPaused);
    }
    Ok(listing)
}

pub(super) fn refuse_unbookable_dates(
    stay: &Stay,
    time_zone: &str,
    now: DateTime<Utc>,
) -> Result<(), Error> {
    let today = stays::date_in(now, time_zone)?;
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
    Ok(())
}

pub(super) async fn clear_guest(
    screening: &dyn GuestScreening,
    listings: &dyn Listings,
    guest_id: Uuid,
    stay: &Stay,
) -> Result<(), Error> {
    screening
        .screen(guest_id, stay.listing_id, stay.starts_on, stay.ends_on)
        .await
        .map_err(Error::Screening)?;
    if listings
        .dates_taken(stay.listing_id, stay.starts_on, stay.ends_on)
        .await?
    {
        return Err(Error::DatesUnavailable);
    }
    Ok(())
}

pub(super) async fn remember_visit(
    listings: &dyn Listings,
    guest_id: Uuid,
    stay: &Stay,
    quoted_cleaning_cents: Option<i64>,
    sent_email: Option<&str>,
) {
    if let Err(error) = listings
        .record_visit(guest_id, stay, quoted_cleaning_cents, sent_email)
        .await
    {
        tracing::error!(listing_id = %stay.listing_id, %error, "A guest was sent to a host's site without being tracked");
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
        pms::Error::AgainstRule(rule) => Error::AgainstRule(*rule),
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

fn matching_nights(stay_cents: i64, nights: Vec<(NaiveDate, i64)>) -> Vec<NightPrice> {
    let nights_cents: i64 = nights.iter().map(|(_, cents)| cents).sum();
    if nights_cents != stay_cents {
        if !nights.is_empty() {
            tracing::info!(
                nights_cents,
                stay_cents,
                "Hospitable's nightly prices do not add up to its quote"
            );
        }
        return Vec::new();
    }
    nights
        .into_iter()
        .map(|(date, amount_cents)| NightPrice { date, amount_cents })
        .collect()
}

fn checkout_quote(
    quote: StayQuote,
    nights: i64,
    nightly: Vec<(NaiveDate, i64)>,
    booking_email: Option<String>,
) -> CheckoutQuote {
    let nightly = matching_nights(quote.stay_cents, nightly);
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
        nights: nightly,
        total_cents: quote.total_cents,
        booking_email,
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

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

use super::{
    AdminListing, BOOKING_EVENT_KIND, Booking, BookingEvent, Cancellation, CancelledBy, Decision,
    Error, Event, HOST_CANCELLATION_PERIOD, JOB_BATCH_SIZE, LISTING_EVENT_KIND, ListingEvent,
    MAX_LISTED_LISTINGS, MAX_LISTED_REPORTS, MAX_NOTE_CHARS, MAX_PAUSE_REASON_CHARS,
    MAX_POPULAR_CITIES, MAX_POPULAR_CITY_CHARS, MAX_POPULAR_LISTINGS, MAX_REPORT_CHARS, Options,
    POPULARITY_PERIOD, PopularListing, Publisher, REPORT_WINDOW, Report, ReportStatus, Role,
    STATUS_AWAITING_PAYMENT, STATUS_CANCELLED, STATUS_COMPLETED, STATUS_CONFIRMED, Store,
    TeamReport,
};
use crate::bookings::BookingSystem;
use crate::guest_payments::PaymentSettler;
use crate::host_billing::HostFeeReverser;
use crate::listings::PhotoSigner;
use crate::stays::{self, Clock};

const CANCEL_TIMEOUT: Duration = Duration::from_secs(60);
const COVER_PHOTO_URL_LIFETIME: Duration = Duration::from_secs(60 * 60);

#[derive(Clone)]
pub struct CancellationService {
    store: Arc<dyn Store>,
    publisher: Arc<dyn Publisher>,
    photos: Option<Arc<dyn PhotoSigner>>,
    host_fees: Option<Arc<dyn HostFeeReverser>>,
    guest_payments: Option<Arc<dyn PaymentSettler>>,
    booking_system: Option<Arc<dyn BookingSystem>>,
    now: Clock,
}

impl CancellationService {
    pub fn new(store: Arc<dyn Store>, publisher: Arc<dyn Publisher>) -> Self {
        Self {
            store,
            publisher,
            photos: None,
            host_fees: None,
            guest_payments: None,
            booking_system: None,
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    pub fn with_host_fees(mut self, fees: Arc<dyn HostFeeReverser>) -> Self {
        self.host_fees = Some(fees);
        self
    }

    pub fn with_guest_payments(mut self, payments: Arc<dyn PaymentSettler>) -> Self {
        self.guest_payments = Some(payments);
        self
    }

    pub fn with_booking_system(mut self, booking_system: Arc<dyn BookingSystem>) -> Self {
        self.booking_system = Some(booking_system);
        self
    }

    fn settle_and_take_back(&self, booking_ids: Vec<Uuid>) {
        if let Some(system) = &self.booking_system {
            system.take_back_soon(booking_ids.clone());
        }
        if let Some(payments) = &self.guest_payments {
            payments.settle_soon(booking_ids);
        }
    }

    pub fn with_listing_photos(mut self, photos: Arc<dyn PhotoSigner>) -> Self {
        self.photos = Some(photos);
        self
    }

    async fn reverse_host_fee(&self, host_id: Uuid, booking_id: Uuid, deadline: Option<Instant>) {
        let Some(fees) = &self.host_fees else {
            return;
        };
        let reversal = fees.reverse(host_id, booking_id);
        let failure = match deadline {
            Some(deadline) => match timeout_at(deadline, reversal).await {
                Ok(outcome) => outcome.err().map(|error| error.to_string()),
                Err(_) => Some(Error::TimedOut.to_string()),
            },
            None => reversal.await.err().map(|error| error.to_string()),
        };
        if let Some(error) = failure {
            tracing::error!(error, %booking_id, "Reverse host fee");
        }
    }

    pub async fn options(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Options, Error> {
        let booking = self.store.booking(actor_id, booking_id).await?;
        options_for(&booking, actor_id, (self.now)())
    }

    pub async fn cancel(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Options, Error> {
        let booking = self.store.booking(actor_id, booking_id).await?;
        let now = (self.now)();
        let options = options_for(&booking, actor_id, now)?;
        if !options.can_cancel {
            return Err(Error::NotCancellable);
        }
        let (cancelled_by, other) = match options.role {
            Role::Host => (CancelledBy::Host, booking.guest_id),
            Role::Guest => (CancelledBy::Guest, booking.host_id),
        };
        let cancellation = Cancellation {
            booking_id: booking.booking_id,
            guest_id: booking.guest_id,
            host_id: booking.host_id,
            listing_id: booking.listing_id,
            cancelled_by,
        };
        let service = self.clone();
        let finishing = tokio::spawn(async move {
            service
                .finish_cancellation(actor_id, booking_id, cancellation, other, now)
                .await
        });
        match finishing.await {
            Ok(outcome) => outcome,
            Err(failure) => std::panic::resume_unwind(failure.into_panic()),
        }
    }

    async fn finish_cancellation(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
        cancellation: Cancellation,
        other: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Options, Error> {
        let deadline = Instant::now() + CANCEL_TIMEOUT;
        timeout_at(
            deadline,
            self.store
                .cancel(actor_id, cancellation, now - HOST_CANCELLATION_PERIOD),
        )
        .await
        .map_err(|_| Error::TimedOut)??;
        self.settle_and_take_back(vec![booking_id]);
        self.reverse_host_fee(
            cancellation.host_id,
            cancellation.booking_id,
            Some(deadline),
        )
        .await;
        self.publish_booking(other, booking_id, STATUS_CANCELLED);
        timeout_at(deadline, self.options(actor_id, booking_id))
            .await
            .map_err(|_| Error::TimedOut)?
    }

    fn publish_booking(&self, account_id: Uuid, booking_id: Uuid, status: &str) {
        self.publisher.publish(
            account_id,
            BOOKING_EVENT_KIND,
            &Event::Booking(BookingEvent {
                booking_id,
                status: status.to_owned(),
            }),
        );
    }

    fn publish_listing(&self, host_id: Uuid, listing_id: Uuid, paused: bool) {
        self.publisher.publish(
            host_id,
            LISTING_EVENT_KIND,
            &Event::Listing(ListingEvent { listing_id, paused }),
        );
    }

    pub async fn report(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
        details: &str,
    ) -> Result<Options, Error> {
        let details = details.trim();
        let length = details.chars().count();
        if length == 0 || length > MAX_REPORT_CHARS {
            return Err(Error::InvalidReport(format!(
                "describe the problem in 1-{MAX_REPORT_CHARS} characters"
            )));
        }
        let booking = self.store.booking(guest_id, booking_id).await?;
        let options = options_for(&booking, guest_id, (self.now)())?;
        if booking.report.is_some() {
            return Err(Error::AlreadyReported);
        }
        if !options.can_report {
            return Err(Error::ReportClosed);
        }
        self.store
            .create_report(&Report {
                booking_id,
                guest_id,
                host_id: booking.host_id,
                listing_title: booking.listing_title,
                details: details.to_owned(),
                status: ReportStatus::Open,
                note: String::new(),
                created_at: DateTime::default(),
            })
            .await?;
        self.publish_booking(booking.host_id, booking_id, &booking.status);
        self.options(guest_id, booking_id).await
    }

    pub async fn reports(
        &self,
        admin_id: Uuid,
        status: ReportStatus,
    ) -> Result<Vec<TeamReport>, Error> {
        self.require_admin(admin_id).await?;
        self.store
            .team_reports(admin_id, status, MAX_LISTED_REPORTS)
            .await
    }

    pub async fn team_cancel(&self, admin_id: Uuid, booking_id: Uuid) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let booking = self.store.suspended_booking(admin_id, booking_id).await?;
        if booking.status == STATUS_CONFIRMED && (self.now)() >= check_in_at(&booking)? {
            return Err(Error::StayUnderway);
        }
        let cancellation = Cancellation {
            booking_id: booking.booking_id,
            guest_id: booking.guest_id,
            host_id: booking.host_id,
            listing_id: booking.listing_id,
            cancelled_by: CancelledBy::Team,
        };
        self.store
            .team_cancel(admin_id, cancellation, &booking.status)
            .await?;
        tracing::info!(%booking_id, %admin_id, "Booking cancelled by the team");
        self.settle_and_take_back(vec![booking_id]);
        self.reverse_host_fee(booking.host_id, booking.booking_id, None)
            .await;
        self.publish_booking(booking.guest_id, booking_id, STATUS_CANCELLED);
        if booking.status != STATUS_AWAITING_PAYMENT {
            self.publish_booking(booking.host_id, booking_id, STATUS_CANCELLED);
        }
        Ok(())
    }

    pub async fn resolve(
        &self,
        admin_id: Uuid,
        booking_id: Uuid,
        decision: Decision,
    ) -> Result<Report, Error> {
        self.require_admin(admin_id).await?;
        let decision = Decision {
            note: decision.note.trim().to_owned(),
        };
        if decision.note.chars().count() > MAX_NOTE_CHARS {
            return Err(Error::InvalidReport("check the note".to_owned()));
        }
        let report = self
            .store
            .resolve(admin_id, booking_id, &decision, (self.now)())
            .await?;
        self.publish_booking(report.guest_id, booking_id, report.status.as_str());
        Ok(report)
    }

    pub async fn admin_listings(&self, admin_id: Uuid) -> Result<Vec<AdminListing>, Error> {
        self.require_admin(admin_id).await?;
        let since = (self.now)() - HOST_CANCELLATION_PERIOD;
        let mut listings = self
            .store
            .admin_listings(admin_id, since, MAX_LISTED_LISTINGS)
            .await?;
        for listing in &mut listings {
            listing.cover_photo_url = self
                .signed_cover_photo(listing.listing_id, &listing.cover_photo_key)
                .await;
        }
        Ok(listings)
    }

    pub async fn popular_listings(
        &self,
        admin_id: Uuid,
        cities: &[String],
    ) -> Result<Vec<PopularListing>, Error> {
        self.require_admin(admin_id).await?;
        let since = (self.now)() - POPULARITY_PERIOD;
        let mut listings = self
            .store
            .popular_listings(
                admin_id,
                since,
                &popular_cities(cities),
                MAX_POPULAR_LISTINGS,
            )
            .await?;
        for listing in &mut listings {
            listing.cover_photo_url = self
                .signed_cover_photo(listing.listing_id, &listing.cover_photo_key)
                .await;
        }
        Ok(listings)
    }

    async fn signed_cover_photo(&self, listing_id: Uuid, key: &str) -> String {
        let Some(photos) = &self.photos else {
            return String::new();
        };
        if key.is_empty() {
            return String::new();
        }
        match photos.presign_download(key, COVER_PHOTO_URL_LIFETIME).await {
            Ok(url) => url,
            Err(error) => {
                tracing::error!(%listing_id, %error, "presign listing cover photo");
                String::new()
            }
        }
    }

    pub async fn pause_listing(
        &self,
        admin_id: Uuid,
        listing_id: Uuid,
        reason: &str,
    ) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let reason = reason.trim();
        let length = reason.chars().count();
        if length == 0 || length > MAX_PAUSE_REASON_CHARS {
            return Err(Error::InvalidReason);
        }
        let host_id = self
            .store
            .pause_listing(admin_id, listing_id, reason)
            .await?;
        tracing::info!(%listing_id, %admin_id, "Listing paused by the team");
        self.publish_listing(host_id, listing_id, true);
        Ok(())
    }

    pub async fn unpause_listing(&self, admin_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let host_id = self
            .store
            .unpause_listing(admin_id, listing_id, (self.now)())
            .await?;
        tracing::info!(%listing_id, %admin_id, "Listing pause lifted");
        self.publish_listing(host_id, listing_id, false);
        Ok(())
    }

    pub async fn expire_requests(&self) -> Result<usize, Error> {
        let requests = self
            .store
            .expired_requests(JOB_BATCH_SIZE)
            .await
            .map_err(|error| Error::Expiry(format!("list expired requests: {error}")))?;
        let mut expired = Vec::new();
        let mut failures = Vec::new();
        for request in requests {
            match self.store.expire(request).await {
                Ok(()) => expired.push(request.booking_id),
                Err(Error::NotCancellable) => {}
                Err(error) => {
                    failures.push(format!("expire booking {}: {error}", request.booking_id));
                }
            }
        }
        let count = expired.len();
        self.settle_and_take_back(expired);
        if failures.is_empty() {
            Ok(count)
        } else {
            Err(Error::Expiry(failures.join("\n")))
        }
    }

    async fn require_admin(&self, account_id: Uuid) -> Result<(), Error> {
        if self.store.is_admin(account_id).await? {
            Ok(())
        } else {
            Err(Error::NotAdmin)
        }
    }
}

pub fn popular_cities(cities: &[String]) -> Vec<String> {
    let mut picked: Vec<String> = Vec::new();
    for city in cities {
        let name: String = city
            .trim()
            .chars()
            .filter_map(|character| character.to_lowercase().next())
            .collect();
        if name.is_empty()
            || picked.contains(&name)
            || name.chars().count() > MAX_POPULAR_CITY_CHARS
        {
            continue;
        }
        picked.push(name);
        if picked.len() == MAX_POPULAR_CITIES {
            break;
        }
    }
    picked
}

fn check_in_at(booking: &Booking) -> Result<DateTime<Utc>, Error> {
    Ok(stays::moment(
        booking.starts_on,
        &booking.check_in_time,
        &booking.time_zone,
    )?)
}

pub(super) fn options_for(
    booking: &Booking,
    actor_id: Uuid,
    now: DateTime<Utc>,
) -> Result<Options, Error> {
    let check_in_at = check_in_at(booking)?;
    let role = if booking.host_id == actor_id {
        Role::Host
    } else {
        Role::Guest
    };
    let closes = check_in_at + REPORT_WINDOW;
    let underway = booking.status == STATUS_CONFIRMED || booking.status == STATUS_COMPLETED;
    let can_report = role == Role::Guest
        && underway
        && booking.report.is_none()
        && now >= check_in_at
        && now < closes;
    Ok(Options {
        booking_id: booking.booking_id,
        role,
        can_cancel: booking.status == STATUS_CONFIRMED && now < check_in_at,
        can_report,
        report_closes_at: can_report.then_some(closes),
        cancellation: booking.cancellation,
        report: booking.report.clone(),
    })
}

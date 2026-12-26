use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Days, NaiveDate, TimeDelta, Utc};
use tracing::Instrument;
use uuid::Uuid;

use super::{
    Admission, BOOKING_EVENT_KIND, BanChecker, Booking, BookingEvent, BookingStore, BookingSystem,
    CalendarSyncer, CreateBookingInput, Detail, DetailStore, Error, GuestDiscounts, GuestGate,
    GuestPayments, GuestTierResolver, HostFees, LinkChecker, MAX_DAYS_AHEAD,
    MAX_DECLINE_REASON_LENGTH, MAX_OPEN_REQUESTS, PaymentState, Publisher, Reserved, Role, Status,
    VerificationChecker,
};
use crate::listings::HostPms;
use crate::{contact_info, stays};

const MINIMUM_ANSWER_WINDOW: TimeDelta = TimeDelta::hours(1);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub struct BookingService {
    store: Arc<dyn BookingStore>,
    details: Option<Arc<dyn DetailStore>>,
    verified: Option<Arc<dyn VerificationChecker>>,
    gate: Option<Arc<dyn GuestGate>>,
    links: Option<Arc<dyn LinkChecker>>,
    calendars: Option<Arc<dyn CalendarSyncer>>,
    publisher: Option<Arc<dyn Publisher>>,
    bans: Option<Arc<dyn BanChecker>>,
    discounts: Option<Arc<dyn GuestDiscounts>>,
    tiers: Option<Arc<dyn GuestTierResolver>>,
    host_fees: Option<Arc<dyn HostFees>>,
    guest_payments: Option<Arc<dyn GuestPayments>>,
    booking_system: Option<Arc<dyn BookingSystem>>,
    property_systems: Option<Arc<dyn HostPms>>,
    pub(super) now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    pub(super) new_id: Arc<dyn Fn() -> Uuid + Send + Sync>,
}

impl BookingService {
    pub fn new(store: Arc<dyn BookingStore>) -> Self {
        Self {
            store,
            details: None,
            verified: None,
            gate: None,
            links: None,
            calendars: None,
            publisher: None,
            bans: None,
            discounts: None,
            tiers: None,
            host_fees: None,
            guest_payments: None,
            booking_system: None,
            property_systems: None,
            now: Arc::new(Utc::now),
            new_id: Arc::new(Uuid::new_v4),
        }
    }

    pub fn with_verification(mut self, checker: Arc<dyn VerificationChecker>) -> Self {
        self.verified = Some(checker);
        self
    }

    pub fn with_gate(mut self, gate: Arc<dyn GuestGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    pub fn with_link_check(mut self, links: Arc<dyn LinkChecker>) -> Self {
        self.links = Some(links);
        self
    }

    pub fn with_calendars(mut self, calendars: Arc<dyn CalendarSyncer>) -> Self {
        self.calendars = Some(calendars);
        self
    }

    pub fn with_bans(mut self, bans: Arc<dyn BanChecker>) -> Self {
        self.bans = Some(bans);
        self
    }

    pub fn with_discounts(mut self, discounts: Arc<dyn GuestDiscounts>) -> Self {
        self.discounts = Some(discounts);
        self
    }

    pub fn with_guest_tiers(mut self, tiers: Arc<dyn GuestTierResolver>) -> Self {
        self.tiers = Some(tiers);
        self
    }

    pub fn with_details(mut self, details: Arc<dyn DetailStore>) -> Self {
        self.details = Some(details);
        self
    }

    pub fn with_host_fees(mut self, fees: Arc<dyn HostFees>) -> Self {
        self.host_fees = Some(fees);
        self
    }

    pub fn with_guest_payments(mut self, payments: Arc<dyn GuestPayments>) -> Self {
        self.guest_payments = Some(payments);
        self
    }

    pub fn with_booking_system(mut self, booking_system: Arc<dyn BookingSystem>) -> Self {
        self.booking_system = Some(booking_system);
        self
    }

    pub fn with_property_systems(mut self, systems: Arc<dyn HostPms>) -> Self {
        self.property_systems = Some(systems);
        self
    }

    pub fn with_publisher(mut self, publisher: Arc<dyn Publisher>) -> Self {
        self.publisher = Some(publisher);
        self
    }

    pub async fn create_booking(
        &self,
        guest_id: Uuid,
        input: CreateBookingInput,
    ) -> Result<Booking, Error> {
        validate_create_input(&input)?;
        self.refuse_when_host_takes_checkout(input.listing_id)
            .await?;
        let payments = self.payments_for(input.listing_id).await?;
        self.refuse_against_listing_rules(guest_id, &input, payments.is_some())
            .await?;
        if payments.is_some() && !input.can_take_payment {
            return Err(Error::AppUpdateNeeded);
        }

        let admission = self
            .screen_guest(guest_id, input.listing_id, input.starts_on, input.ends_on)
            .await?;

        let mut booking = Booking {
            verification_id: admission.verification_id,
            verification_level: admission.level,
            id: (self.new_id)(),
            listing_id: input.listing_id,
            guest_id,
            status: match &payments {
                Some(_) => Status::AwaitingPayment,
                None => Status::Requested,
            },
            pays_here: payments.is_some(),
            starts_on: input.starts_on,
            ends_on: input.ends_on,
            created_at: (self.now)(),
            expected_total_cents: input.expected_total_cents,
            ..Booking::default()
        };

        if let Some(discounts) = &self.discounts {
            booking.discount_percent = discounts
                .percent_for(guest_id, input.listing_id)
                .await
                .map_err(|error| Error::Check("work out guest discount", error))?;
        }

        match (
            &payments,
            self.refuse_overlapping_trips(guest_id, &input).await,
        ) {
            (Some(payments), Err(Error::TripOverlap(trip))) if is_same_checkout(&trip, &input) => {
                if let Some(checkout_url) = self
                    .open_page_of(payments.as_ref(), guest_id, trip.booking.id)
                    .await?
                {
                    return Ok(Booking {
                        checkout_url,
                        ..trip.booking
                    });
                }
                self.refuse_overlapping_trips(guest_id, &input).await?;
            }
            (_, outcome) => outcome?,
        }

        self.store.create(guest_id, &booking).await?;
        if let Some(payments) = &payments {
            booking.checkout_url = payments
                .open_checkout(guest_id, booking.id)
                .await
                .map_err(|_| Error::CheckoutUnavailable)?;
        }
        Ok(booking)
    }

    async fn refuse_when_host_takes_checkout(&self, listing_id: Uuid) -> Result<(), Error> {
        let Some(systems) = &self.property_systems else {
            return Ok(());
        };
        let on_host_page = systems
            .has_checkout_page(listing_id)
            .await
            .map_err(|error| Error::Check("check host checkout page", anyhow::anyhow!(error)))?;
        if on_host_page {
            return Err(Error::HostCheckoutOnly);
        }
        Ok(())
    }

    async fn payments_for(
        &self,
        listing_id: Uuid,
    ) -> Result<Option<Arc<dyn GuestPayments>>, Error> {
        let Some(payments) = &self.guest_payments else {
            return Ok(None);
        };
        let takes_payment = payments
            .takes_payment(listing_id)
            .await
            .map_err(|error| Error::Check("check whether the place takes payment", error))?;
        Ok(takes_payment.then(|| payments.clone()))
    }

    async fn open_page_of(
        &self,
        payments: &dyn GuestPayments,
        guest_id: Uuid,
        booking_id: Uuid,
    ) -> Result<Option<String>, Error> {
        payments
            .continue_checkout(guest_id, booking_id)
            .await
            .map_err(|error| {
                tracing::error!(%booking_id, %error, "Continue checkout");
                Error::CheckoutUnavailable
            })
    }

    pub async fn continue_checkout(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
    ) -> Result<String, Error> {
        let detail = self.details().get(guest_id, booking_id).await?;
        if detail.booking.guest_id != guest_id {
            return Err(Error::BookingNotFound);
        }
        let Some(payments) = self.payments_behind(&detail) else {
            return Err(Error::CheckoutEnded);
        };
        self.open_page_of(payments, guest_id, booking_id)
            .await?
            .ok_or(Error::CheckoutEnded)
    }

    fn payments_behind(&self, detail: &Detail) -> Option<&dyn GuestPayments> {
        self.guest_payments
            .as_deref()
            .filter(|_| detail.booking.pays_here)
    }

    pub async fn screen_guest(
        &self,
        guest_id: Uuid,
        listing_id: Uuid,
        starts_on: NaiveDate,
        ends_on: NaiveDate,
    ) -> Result<Admission, Error> {
        if let Some(gate) = &self.gate {
            return gate.admit(guest_id, listing_id, starts_on, ends_on).await;
        }
        let Some(verified) = &self.verified else {
            return Ok(Admission::default());
        };
        let current = verified
            .current_verification_id(guest_id)
            .await
            .map_err(|error| Error::Check("check verification", error))?;
        Ok(Admission {
            level: String::new(),
            verification_id: Some(current.ok_or(Error::VerificationRequired)?),
        })
    }

    fn details(&self) -> &dyn DetailStore {
        self.details
            .as_deref()
            .expect("booking details store is not configured")
    }

    async fn require_host_id(&self, host_id: Uuid) -> Result<(), Error> {
        let Some(verified) = &self.verified else {
            return Ok(());
        };
        verified
            .current_verification_id(host_id)
            .await
            .map_err(|error| Error::Check("check host verification", error))?
            .map(|_| ())
            .ok_or(Error::HostIdRequired)
    }

    async fn refuse_overlapping_trips(
        &self,
        guest_id: Uuid,
        input: &CreateBookingInput,
    ) -> Result<(), Error> {
        let Some(details) = &self.details else {
            return Ok(());
        };
        let others = details
            .list_overlapping(guest_id, input.starts_on, input.ends_on)
            .await
            .map_err(|error| Error::Check("find overlapping trips", error.into()))?;
        match others.into_iter().next() {
            Some(trip) => Err(Error::TripOverlap(Box::new(trip))),
            None => Ok(()),
        }
    }

    pub async fn get(&self, actor_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        let mut detail = self.details().get(actor_id, booking_id).await?;
        if detail.booking.status == Status::AwaitingPayment
            && detail.booking.guest_id == actor_id
            && let Some(payments) = self.payments_behind(&detail)
        {
            payments.look_again(actor_id, booking_id).await;
            detail = self.details().get(actor_id, booking_id).await?;
        }
        Ok(self.with_guest_tier(detail).await)
    }

    pub async fn list_for_guest(&self, guest_id: Uuid) -> Result<Vec<Detail>, Error> {
        self.details().list_for_guest(guest_id).await
    }

    pub async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        let mut details = self.details().list_for_host(host_id).await?;
        self.add_guest_tiers(&mut details).await;
        Ok(details)
    }

    pub async fn list_requests_for_host(&self, host_id: Uuid) -> Result<Vec<Detail>, Error> {
        let mut details = self.details().list_requests_for_host(host_id).await?;
        self.add_guest_tiers(&mut details).await;
        Ok(details)
    }

    async fn with_guest_tier(&self, mut detail: Detail) -> Detail {
        if detail.role == Role::Host {
            self.add_guest_tiers(std::slice::from_mut(&mut detail))
                .await;
        }
        detail
    }

    async fn add_guest_tiers(&self, details: &mut [Detail]) {
        let Some(tiers) = &self.tiers else {
            return;
        };
        let mut resolved: HashMap<Uuid, &'static str> = HashMap::with_capacity(details.len());
        for detail in details {
            if detail.role != Role::Host {
                continue;
            }
            let guest_id = detail.booking.guest_id;
            let tier = match resolved.get(&guest_id) {
                Some(tier) => *tier,
                None => match tiers.tier_of(guest_id).await {
                    Ok(tier) => {
                        resolved.insert(guest_id, tier.as_str());
                        tier.as_str()
                    }
                    Err(error) => {
                        tracing::warn!(
                            booking_id = %detail.booking.id,
                            %error,
                            "Guest tier unavailable"
                        );
                        continue;
                    }
                },
            };
            detail.guest_tier = tier.to_owned();
        }
    }

    pub async fn approve(&self, host_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        let detail = self.details().get(host_id, booking_id).await?;
        if detail.role != Role::Host {
            return Err(Error::BookingNotFound);
        }
        if detail.listing_paused {
            return Err(Error::ListingPaused);
        }
        let earliest_approvable = stays::date_in(
            (self.now)() - MINIMUM_ANSWER_WINDOW,
            &detail.listing_time_zone,
        )?;
        if detail.booking.starts_on < earliest_approvable {
            return Err(Error::StayAlreadyStarted);
        }
        self.require_host_id(host_id).await?;
        if !detail.booking.pays_here {
            self.require_host_billing(host_id).await?;
        }
        self.refuse_banned_guest(detail.booking.guest_id).await?;
        if let Some(links) = &self.links {
            let linked = links
                .linked_to_ban(detail.booking.guest_id)
                .await
                .map_err(|error| Error::Check("check guest links", error))?;
            if linked {
                return Err(Error::BookingRefused);
            }
        }
        if detail.booking.status == Status::Requested
            && let Some(calendars) = &self.calendars
            && let Err(error) = calendars
                .sync_listing(host_id, detail.booking.listing_id)
                .await
        {
            tracing::warn!(
                listing_id = %detail.booking.listing_id,
                %error,
                "Sync calendars before approval"
            );
        }
        let service = self.clone();
        let approval = async move {
            tokio::time::timeout(
                APPROVAL_TIMEOUT,
                service.confirm_and_charge(host_id, booking_id, detail),
            )
            .await
            .unwrap_or(Err(Error::ApprovalTimedOut))
        };
        match tokio::spawn(approval.in_current_span()).await {
            Ok(outcome) => outcome,
            Err(failure) if failure.is_panic() => std::panic::resume_unwind(failure.into_panic()),
            Err(failure) => Err(Error::Other(failure.into())),
        }
    }

    async fn confirm_and_charge(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        detail: Detail,
    ) -> Result<Detail, Error> {
        if detail.booking.status != Status::Requested {
            return Err(Error::NotAwaitingApproval);
        }
        self.refuse_while_payments_are_paused(&detail).await?;
        self.reserve_at_the_booking_system(&detail).await?;
        if let Err(error) = self
            .details()
            .decide(host_id, booking_id, Status::Confirmed, "", (self.now)())
            .await
        {
            self.take_back_reservation(booking_id);
            return Err(error);
        }
        if detail.booking.pays_here {
            if let Some(payments) = self.payments_behind(&detail) {
                payments.charge_or_release(booking_id).await;
            }
        } else {
            self.charge_host_fee(&detail).await;
        }
        let approved = self
            .finish(host_id, booking_id, detail.booking.guest_id)
            .await?;
        if approved.payment == Some(PaymentState::Failed) {
            self.take_back_reservation(booking_id);
            return Err(Error::PaymentFailed);
        }
        Ok(approved)
    }

    async fn reserve_at_the_booking_system(&self, detail: &Detail) -> Result<(), Error> {
        let Some(system) = &self.booking_system else {
            return Ok(());
        };
        if system.reserve(detail).await? != Reserved::DatesTaken {
            return Ok(());
        }
        self.release_hold(detail);
        let ended = self
            .details()
            .get(detail.host_id, detail.booking.id)
            .await?;
        self.publish(detail.booking.guest_id, &ended);
        self.publish(detail.host_id, &ended);
        Err(Error::DatesTaken)
    }

    fn take_back_reservation(&self, booking_id: Uuid) {
        if let Some(system) = &self.booking_system {
            system.take_back_soon(vec![booking_id]);
        }
    }

    async fn refuse_while_payments_are_paused(&self, detail: &Detail) -> Result<(), Error> {
        if !detail.booking.pays_here {
            return Ok(());
        }
        let Some(payments) = self.payments_behind(detail) else {
            return Err(Error::PaymentsPaused);
        };
        let can_charge = payments
            .can_charge(detail.booking.listing_id)
            .await
            .map_err(|error| Error::Check("check whether the guest can be charged", error))?;
        if !can_charge {
            tracing::error!(
                booking_id = %detail.booking.id,
                "A host tried to accept a request while guest payments are off"
            );
            return Err(Error::PaymentsPaused);
        }
        Ok(())
    }

    async fn require_host_billing(&self, host_id: Uuid) -> Result<(), Error> {
        let Some(fees) = &self.host_fees else {
            return Ok(());
        };
        let ready = fees
            .ready(host_id)
            .await
            .map_err(|error| Error::Check("check host billing", error))?;
        if !ready {
            return Err(Error::HostBillingRequired);
        }
        Ok(())
    }

    async fn charge_host_fee(&self, detail: &Detail) {
        let Some(fees) = &self.host_fees else {
            return;
        };
        let charged = fees
            .charge(
                detail.host_id,
                detail.booking.id,
                detail.total_cents,
                &detail.currency,
            )
            .await;
        if let Err(error) = charged {
            tracing::error!(%error, booking_id = %detail.booking.id, "Charge host fee");
        }
    }

    async fn refuse_banned_guest(&self, guest_id: Uuid) -> Result<(), Error> {
        let Some(bans) = &self.bans else {
            return Ok(());
        };
        let banned = bans
            .is_banned(guest_id)
            .await
            .map_err(|error| Error::Check("check guest ban", anyhow::Error::from_boxed(error)))?;
        if banned {
            return Err(Error::GuestBanned);
        }
        Ok(())
    }

    pub async fn decline(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        reason: &str,
    ) -> Result<Detail, Error> {
        let reason = reason.trim();
        if reason.chars().count() > MAX_DECLINE_REASON_LENGTH {
            return Err(Error::DeclineReasonTooLong);
        }
        if contact_info::found(reason) {
            return Err(Error::DeclineReasonContact);
        }
        self.details()
            .decide(host_id, booking_id, Status::Declined, reason, (self.now)())
            .await?;
        let detail = self.details().get(host_id, booking_id).await?;
        self.release_hold(&detail);
        self.take_back_reservation(booking_id);
        self.publish(detail.booking.guest_id, &detail);
        Ok(detail)
    }

    fn release_hold(&self, detail: &Detail) {
        if let Some(payments) = self.payments_behind(detail) {
            payments.release_soon(detail.booking.id);
        }
    }

    pub async fn cancel(&self, guest_id: Uuid, booking_id: Uuid) -> Result<Detail, Error> {
        let mut current = self.details().get(guest_id, booking_id).await?;
        if current.booking.guest_id != guest_id {
            return Err(Error::BookingNotFound);
        }
        if current.booking.status == Status::AwaitingPayment
            && let Some(payments) = self.payments_behind(&current)
        {
            payments
                .end_checkout(booking_id)
                .await
                .map_err(|error| Error::Check("end checkout", error))?;
            current = self.details().get(guest_id, booking_id).await?;
            match current.booking.status {
                Status::Cancelled => return Ok(current),
                Status::AwaitingPayment => return Err(Error::PaymentsPaused),
                _ => {}
            }
        }
        if current.booking.status != Status::Requested {
            return Err(Error::NotCancellable);
        }
        self.details().cancel_by_guest(guest_id, booking_id).await?;
        let detail = self.details().get(guest_id, booking_id).await?;
        self.release_hold(&detail);
        self.take_back_reservation(booking_id);
        self.publish(detail.host_id, &detail);
        Ok(detail)
    }

    async fn finish(
        &self,
        actor_id: Uuid,
        booking_id: Uuid,
        notify: Uuid,
    ) -> Result<Detail, Error> {
        let detail = self.details().get(actor_id, booking_id).await?;
        self.publish(notify, &detail);
        Ok(self.with_guest_tier(detail).await)
    }

    fn publish(&self, user_id: Uuid, detail: &Detail) {
        if let Some(publisher) = &self.publisher {
            publisher.publish(
                user_id,
                BOOKING_EVENT_KIND,
                &BookingEvent {
                    booking_id: detail.booking.id,
                    status: detail.booking.status,
                },
            );
        }
    }

    pub(super) async fn refuse_against_listing_rules(
        &self,
        guest_id: Uuid,
        input: &CreateBookingInput,
        pays_here: bool,
    ) -> Result<(), Error> {
        let rules = self
            .store
            .listing_rules(guest_id, input.listing_id, input.starts_on)
            .await?;
        let today = stays::date_in((self.now)(), &rules.time_zone)?;
        if input.starts_on < today {
            return Err(invalid("starts_on cannot be in the past"));
        }
        let furthest = today.checked_add_days(Days::new(MAX_DAYS_AHEAD));
        if furthest.is_some_and(|furthest| input.starts_on > furthest) {
            return Err(invalid(format!(
                "starts_on cannot be more than {MAX_DAYS_AHEAD} days ahead"
            )));
        }
        if rules.host_billing_hold && !pays_here {
            return Err(Error::ListingPaused);
        }
        if rules.open_requests >= MAX_OPEN_REQUESTS {
            return Err(Error::TooManyOpenRequests);
        }
        if (input.ends_on - input.starts_on).num_days() < rules.minimum_nights {
            return Err(Error::StayTooShort(rules.minimum_nights));
        }
        Ok(())
    }
}

fn is_same_checkout(trip: &Detail, input: &CreateBookingInput) -> bool {
    trip.booking.status == Status::AwaitingPayment
        && trip.booking.listing_id == input.listing_id
        && trip.booking.starts_on == input.starts_on
        && trip.booking.ends_on == input.ends_on
        && input
            .expected_total_cents
            .is_none_or(|expected| expected == trip.total_cents)
}

fn invalid(detail: impl Into<String>) -> Error {
    Error::InvalidBooking(detail.into())
}

pub(super) fn validate_create_input(input: &CreateBookingInput) -> Result<(), Error> {
    if input.listing_id.is_nil() {
        return Err(invalid("listing_id is required"));
    }
    if input.ends_on <= input.starts_on {
        return Err(invalid("ends_on must be after starts_on"));
    }
    if (input.ends_on - input.starts_on).num_days() > stays::MAX_NIGHTS {
        return Err(invalid(format!(
            "a booking cannot exceed {} nights",
            stays::MAX_NIGHTS
        )));
    }
    Ok(())
}

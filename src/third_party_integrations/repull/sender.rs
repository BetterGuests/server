use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Days;
use tokio::time::{Instant, MissedTickBehavior, sleep, timeout, timeout_at};
use tracing::Instrument;
use uuid::Uuid;

use super::service::stops_every_place;
use super::{
    ClaimedSend, Error, Guest, Link, NewReservation, Reservation, ReservationStatus, SendClaim,
    SendState, Synced, Syncer,
};
use crate::bookings::{self, BookingSystem, Detail, Reserved};
use crate::direct_checkout::GuestContacts;

const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(60);
const LONGEST_SEND: Duration = Duration::from_secs(40);
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(200);
const STEPS_TO_TAKE_BACK: usize = 2;
const BATCH_SIZE: i32 = 100;
const CODE_LENGTH: usize = 8;
const NAMELESS_GUEST: &str = "Guest";
const CANCEL_REASON: &str = "Cancelled on Better Guests";
const NIGHTS_CLOSED: &str = "a night was closed at Repull just before sending";
const REFUSED_BY_REPULL: &str = "Repull refused the nights as taken";
const CHANNELS: [&str; 6] = [
    "airbnb",
    "booking",
    "booking_com",
    "vrbo",
    "expedia",
    "tiket",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Held,
    DatesTaken,
    BlockedHere,
    NoLongerOpen,
}

#[derive(Clone)]
pub struct Sender {
    link: Arc<Link>,
    syncer: Arc<Syncer>,
    contacts: Arc<dyn GuestContacts>,
}

pub(crate) fn our_code(booking_id: Uuid) -> String {
    let id = booking_id.simple().to_string().to_uppercase();
    format!("BG-{}", &id[..CODE_LENGTH])
}

fn unclear(what: &str) -> Error {
    Error::NoClearAnswer(what.to_owned())
}

fn is_same_guest(ours: &Guest, theirs: &Guest) -> bool {
    let same = |one: &str, other: &str| {
        !one.trim().is_empty() && one.trim().to_lowercase() == other.trim().to_lowercase()
    };
    if !ours.email.is_empty() && !theirs.email.is_empty() {
        return same(&ours.email, &theirs.email);
    }
    same(
        &format!("{} {}", ours.first_name, ours.last_name),
        &format!("{} {}", theirs.first_name, theirs.last_name),
    )
}

pub(crate) fn came_from_a_channel(reservation: &Reservation) -> bool {
    CHANNELS.contains(&reservation.source.to_lowercase().as_str())
}

fn is_surely_not_made(error: &Error) -> bool {
    matches!(
        error,
        Error::ListingInactive
            | Error::RateLimited { .. }
            | Error::NotFound
            | Error::KeyRefused
            | Error::Refused { .. }
            | Error::CallCapReached { .. }
    )
}

fn is_kept_under_its_key(error: &Error) -> bool {
    matches!(
        error,
        Error::Refused {
            status: 400 | 422,
            ..
        }
    )
}

impl Sender {
    pub fn new(link: Arc<Link>, syncer: Arc<Syncer>, contacts: Arc<dyn GuestContacts>) -> Self {
        Self {
            link,
            syncer,
            contacts,
        }
    }

    async fn send(&self, booking_id: Uuid) -> Result<Outcome, Error> {
        let store = &self.link.store;
        let deadline = Instant::now() + LONGEST_SEND;
        loop {
            match store.save_send(booking_id).await {
                Err(Error::NothingToChange) => return Ok(Outcome::NoLongerOpen),
                saved => saved?,
            }
            if let SendClaim::Yes(send) = store.claim_send(booking_id).await? {
                let step = timeout_at(deadline, self.next_step(&send))
                    .await
                    .unwrap_or(Err(Error::TookTooLong));
                if let Err(error) = &step {
                    self.leave_for_later(&send, error).await;
                }
                match step {
                    Ok(Some(outcome)) => return Ok(outcome),
                    Ok(None) | Err(Error::MovedOn) => {}
                    Err(error) => return Err(error),
                }
            }
            if Instant::now() + LOOK_AGAIN_AFTER >= deadline {
                return Err(Error::TookTooLong);
            }
            sleep(LOOK_AGAIN_AFTER).await;
        }
    }

    async fn leave_for_later(&self, send: &ClaimedSend, error: &Error) {
        let freed = self
            .link
            .store
            .try_again_later(send, &error.to_string())
            .await;
        if let Err(unsaved) = freed
            && !matches!(unsaved, Error::MovedOn)
        {
            tracing::error!(booking_id = %send.booking_id, error = %unsaved, "Free a Repull send");
        }
    }

    async fn next_step(&self, send: &ClaimedSend) -> Result<Option<Outcome>, Error> {
        match send.state {
            SendState::Refused => Ok(Some(Outcome::NoLongerOpen)),
            SendState::Cancelled | SendState::Dropped => Ok(None),
            SendState::Sending | SendState::Sent if send.cancel_due => {
                self.undo(send).await?;
                Ok(None)
            }
            SendState::Sent => self.check_it_still_stands(send).await,
            SendState::Sending => self.place(send).await,
        }
    }

    async fn check_it_still_stands(&self, send: &ClaimedSend) -> Result<Option<Outcome>, Error> {
        let store = &self.link.store;
        let reservation_id = send
            .reservation_id
            .ok_or_else(|| unclear("a sent booking has no number"))?;
        let there = self.link.client.reservation(reservation_id).await?;
        if there.status == ReservationStatus::Cancelled {
            store.record_cancelled(send).await?;
            return Ok(None);
        }
        if (there.place_id, there.check_in, there.check_out)
            != (send.place_id, send.dates.starts_on, send.dates.ends_on)
        {
            return Err(unclear("the booking was changed at Repull"));
        }
        if !matches!(
            there.status,
            ReservationStatus::Confirmed | ReservationStatus::Pending
        ) {
            return Err(unclear("the booking is not marked as held at Repull"));
        }
        self.record_sent(send, &there).await?;
        Ok(Some(Outcome::Held))
    }

    async fn record_sent(&self, send: &ClaimedSend, there: &Reservation) -> Result<(), Error> {
        let store = &self.link.store;
        store.record_sent(send, there.id).await?;
        if let Err(error) = store.save_numbers(send.booking_id, there).await {
            tracing::error!(booking_id = %send.booking_id, %error, "Save the booking numbers of a Repull booking");
        }
        Ok(())
    }

    async fn place(&self, send: &ClaimedSend) -> Result<Option<Outcome>, Error> {
        let Link { client, store, .. } = self.link.as_ref();
        if let Some(there) = self.find(send).await? {
            self.record_sent(send, &there).await?;
            return Ok(Some(Outcome::Held));
        }
        if send.surely_made {
            return Err(Error::BookedOutOfSight);
        }
        let blocked = store.blocked_dates(send.booking_id).await?;
        if blocked.by_others {
            store.ask_cancel(send.booking_id).await?;
            self.undo(send).await?;
            return Ok(Some(Outcome::BlockedHere));
        }
        let cleared_one_of_ours = self.clear_leftovers(send.booking_id).await?;
        if !self.nights_are_open(send).await? {
            if send.asked_at.is_some() && !send.asked_long_ago {
                return Err(unclear(
                    "the nights are closed, maybe by our own earlier try",
                ));
            }
            if cleared_one_of_ours || send.cancelled_before {
                return Err(unclear(
                    "the nights are closed, maybe by our own booking that was just cancelled",
                ));
            }
            return self.refuse(send, NIGHTS_CLOSED).await;
        }
        if blocked.by_repull && self.syncer.sync_listing(send.listing_id).await? != Synced::UpToDate
        {
            return Err(Error::CalendarNotRefreshed);
        }
        let send_key = if send.key_expired {
            store.renew_key(send).await?
        } else {
            send.send_key.clone()
        };
        let wanted = NewReservation {
            place_id: send.place_id,
            connected: send.place_connected,
            check_in: send.dates.starts_on,
            check_out: send.dates.ends_on,
            guest: self.guest(send.guest_id).await?,
            our_code: our_code(send.booking_id),
            pays_here: store.pays_here(send.booking_id).await?,
        };
        store.mark_asked(send).await?;
        match client.create_reservation(&wanted, &send_key).await {
            Ok(made) => {
                if let Err(error) = self.record_sent(send, &made).await {
                    tracing::error!(
                        booking_id = %send.booking_id,
                        reservation_id = made.id,
                        %error,
                        "Save the number of a booking Repull made"
                    );
                    return Err(error);
                }
                Ok(Some(Outcome::Held))
            }
            Err(Error::DatesTaken) => self.refuse(send, REFUSED_BY_REPULL).await,
            Err(error) => {
                self.remember_the_answer(send, &error).await?;
                Err(error)
            }
        }
    }

    async fn remember_the_answer(&self, send: &ClaimedSend, error: &Error) -> Result<(), Error> {
        let store = &self.link.store;
        if matches!(error, Error::BookedOutOfSight) {
            return store.mark_surely_made(send).await;
        }
        if is_kept_under_its_key(error) {
            store.take_back_ask(send, None).await?;
            return store.renew_key(send).await.map(drop);
        }
        if is_surely_not_made(error) {
            return store.take_back_ask(send, send.asked_at).await;
        }
        Ok(())
    }

    async fn nights_are_open(&self, send: &ClaimedSend) -> Result<bool, Error> {
        let stay = send.dates;
        let nights = self
            .link
            .client
            .availability(send.place_id, stay.starts_on, stay.ends_on - Days::new(1))
            .await?;
        Ok(stay
            .starts_on
            .iter_days()
            .take_while(|night| *night < stay.ends_on)
            .all(|wanted| {
                nights
                    .iter()
                    .any(|night| night.date == wanted && night.available)
            }))
    }

    async fn refuse(&self, send: &ClaimedSend, reason: &str) -> Result<Option<Outcome>, Error> {
        self.link.store.record_refused(send, reason).await?;
        let (sender, listing_id) = (self.clone(), send.listing_id);
        tokio::spawn(async move { sender.refresh(listing_id).await }.in_current_span());
        Ok(Some(Outcome::DatesTaken))
    }

    async fn guest(&self, guest_id: Uuid) -> Result<Guest, Error> {
        let found = self
            .contacts
            .contact(guest_id)
            .await
            .map_err(Error::NoGuestDetails)?;
        let first_name = match found.first_name.trim() {
            "" => NAMELESS_GUEST,
            name => name,
        };
        Ok(Guest {
            first_name: first_name.to_owned(),
            last_name: found.last_name.trim().to_owned(),
            email: found.email.trim().to_owned(),
            phone: Some(found.phone.trim().to_owned()).filter(|phone| !phone.is_empty()),
        })
    }

    async fn find(&self, send: &ClaimedSend) -> Result<Option<Reservation>, Error> {
        if send.asked_at.is_none() {
            return Ok(None);
        }
        let there = self
            .link
            .client
            .reservations_on(send.place_id, send.dates.starts_on, send.dates.ends_on)
            .await?;
        let live: Vec<Reservation> = there
            .into_iter()
            .filter(|reservation| {
                reservation.status != ReservationStatus::Cancelled
                    && !came_from_a_channel(reservation)
            })
            .collect();
        if live.is_empty() {
            return Ok(None);
        }
        let numbers: Vec<i64> = live.iter().map(|reservation| reservation.id).collect();
        let unused = self.link.store.unused_reservations(&numbers).await?;
        let guest = self.guest(send.guest_id).await?;
        let (ours, others): (Vec<_>, Vec<_>) = live
            .into_iter()
            .filter(|reservation| unused.contains(&reservation.id))
            .partition(|reservation| {
                reservation
                    .guest
                    .as_ref()
                    .is_some_and(|theirs| is_same_guest(&guest, theirs))
            });
        match ours.as_slice() {
            [found] => Ok(Some(found.clone())),
            [] if others.is_empty() => Ok(None),
            _ => Err(unclear(
                "Repull has bookings on those dates and we cannot tell which is ours",
            )),
        }
    }

    async fn clear_leftovers(&self, booking_id: Uuid) -> Result<bool, Error> {
        let store = &self.link.store;
        let found = store.leftovers(booking_id).await?;
        for leftover in &found {
            if let Err(error) = self.take_back(*leftover).await {
                tracing::error!(booking_id = %leftover, %error, "Clear an old Repull booking");
                return Err(Error::LeftoverHoldsNights);
            }
        }
        if store.leftovers(booking_id).await?.is_empty() {
            Ok(!found.is_empty())
        } else {
            Err(Error::LeftoverHoldsNights)
        }
    }

    async fn undo(&self, send: &ClaimedSend) -> Result<bool, Error> {
        let Link { client, store, .. } = self.link.as_ref();
        if let Some(reservation_id) = send.reservation_id {
            client
                .cancel_reservation(reservation_id, CANCEL_REASON)
                .await?;
            store.record_cancelled(send).await?;
            return Ok(true);
        }
        if let Some(there) = self.find(send).await? {
            self.record_sent(send, &there).await?;
            return Ok(false);
        }
        if send.surely_made {
            return Err(Error::BookedOutOfSight);
        }
        if send.asked_at.is_some() && !send.asked_long_ago {
            return Err(unclear("too soon to be sure that nothing was booked"));
        }
        store.drop_send(send).await?;
        Ok(true)
    }

    async fn take_back(&self, booking_id: Uuid) -> Result<(), Error> {
        let store = &self.link.store;
        match store.ask_cancel(booking_id).await {
            Ok(true) => {}
            Ok(false) | Err(Error::NothingToChange) => return Ok(()),
            Err(error) => return Err(error),
        }
        for _ in 0..STEPS_TO_TAKE_BACK {
            let SendClaim::Yes(send) = store.claim_send(booking_id).await? else {
                return Ok(());
            };
            if !matches!(send.state, SendState::Sending | SendState::Sent) {
                return Ok(());
            }
            let undone = timeout(LONGEST_SEND, self.undo(&send))
                .await
                .unwrap_or(Err(Error::TookTooLong));
            if let Err(error) = &undone {
                self.leave_for_later(&send, error).await;
            }
            if undone? {
                self.refresh(send.listing_id).await;
                return Ok(());
            }
        }
        Ok(())
    }

    async fn refresh(&self, listing_id: Uuid) {
        let refreshed = async {
            let place = self.link.store.place_of(listing_id).await?;
            if place.is_some_and(|place| self.link.settings.on_for(place.host_id)) {
                self.link.store.ask_sync(listing_id).await?;
                self.syncer.sync_listing(listing_id).await?;
            }
            Ok::<_, Error>(())
        };
        if let Err(error) = refreshed.await {
            tracing::error!(%listing_id, %error, "Sync a Repull place after a booking changed");
        }
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval(LOOK_FOR_WORK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.sweep().await {
                tracing::error!(%error, "Finish open Repull bookings");
            }
        }
    }

    pub async fn sweep(&self) -> Result<(), Error> {
        for booking_id in self.link.store.sends_due(BATCH_SIZE).await? {
            match self.take_back(booking_id).await {
                Err(error) if stops_every_place(&error) => return Err(error),
                Err(error) => {
                    tracing::error!(%booking_id, %error, "Take back a Repull booking");
                }
                Ok(()) => {}
            }
        }
        Ok(())
    }
}

#[async_trait]
impl BookingSystem for Sender {
    async fn reserve(&self, detail: &Detail) -> Result<Reserved, bookings::Error> {
        let booking_id = detail.booking.id;
        let place = self
            .link
            .store
            .place_of(detail.booking.listing_id)
            .await
            .map_err(|error| bookings::Error::Check("read the Repull place", error.into()))?;
        if !place.is_some_and(|place| self.link.settings.on_for(place.host_id)) {
            return Ok(Reserved::NotLinked);
        }
        let sender = self.clone();
        let sending =
            tokio::spawn(async move { sender.send(booking_id).await }.in_current_span()).await;
        let outcome = match sending {
            Ok(outcome) => outcome,
            Err(failure) if failure.is_panic() => std::panic::resume_unwind(failure.into_panic()),
            Err(failure) => return Err(bookings::Error::Other(failure.into())),
        };
        match outcome {
            Ok(Outcome::Held) => Ok(Reserved::Held),
            Ok(Outcome::DatesTaken) => Ok(Reserved::DatesTaken),
            Ok(Outcome::BlockedHere) => Err(bookings::Error::BookingOverlaps),
            Ok(Outcome::NoLongerOpen) => Err(bookings::Error::NotAwaitingApproval),
            Err(error) => {
                tracing::error!(%booking_id, %error, "Send a booking to Repull");
                Err(bookings::Error::BookingSystemUnavailable)
            }
        }
    }

    fn take_back_soon(&self, booking_ids: Vec<Uuid>) {
        if booking_ids.is_empty() {
            return;
        }
        let sender = self.clone();
        tokio::spawn(
            async move {
                for booking_id in booking_ids {
                    if let Err(error) = sender.take_back(booking_id).await {
                        tracing::error!(%booking_id, %error, "Cancel at Repull, the job will try again");
                    }
                }
            }
            .in_current_span(),
        );
    }
}

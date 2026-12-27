use std::sync::Arc;
use std::time::Duration;

use tokio::time::MissedTickBehavior;

use super::{Claimed, Error, PostgresStore};
use crate::direct_checkout::GuestContacts;
use crate::host_billing;
use crate::third_party_integrations::pms::GuestDetails;
use crate::third_party_integrations::repull::{
    self, Guest, Link, Reservation, ReservationStatus, came_from_a_channel,
};

const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(60);
const CURRENCY: &str = "usd";

pub struct Service {
    store: Arc<PostgresStore>,
    link: Arc<Link>,
    contacts: Arc<dyn GuestContacts>,
    fees: Arc<host_billing::Service>,
}

fn same(one: &str, other: &str) -> bool {
    let (one, other) = (one.trim().to_lowercase(), other.trim().to_lowercase());
    !one.is_empty() && one == other
}

pub(super) fn is_same_guest(ours: &GuestDetails, theirs: &Guest) -> bool {
    same(&ours.email, &theirs.email)
        || (same(&ours.first_name, &theirs.first_name) && same(&ours.last_name, &theirs.last_name))
}

fn is_booked(reservation: &Reservation) -> bool {
    matches!(
        reservation.status,
        ReservationStatus::Confirmed | ReservationStatus::Completed
    )
}

fn stops_every_look(error: &Error) -> bool {
    matches!(
        error,
        Error::Database { .. }
            | Error::PropertySystem(
                repull::Error::RateLimited { .. }
                    | repull::Error::KeyRefused
                    | repull::Error::CallCapReached { .. }
            )
    )
}

impl Service {
    pub fn new(
        store: Arc<PostgresStore>,
        link: Arc<Link>,
        contacts: Arc<dyn GuestContacts>,
        fees: Arc<host_billing::Service>,
    ) -> Self {
        Self {
            store,
            link,
            contacts,
            fees,
        }
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval(LOOK_FOR_WORK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.sweep().await {
                tracing::error!(%error, "Look for bookings on host sites");
            }
        }
    }

    pub async fn sweep(&self) -> Result<(), Error> {
        while let Some(claimed) = self.store.claim().await? {
            match self.look(&claimed).await {
                Err(error) if stops_every_look(&error) => return Err(error),
                Err(error) => {
                    tracing::error!(site_booking_id = %claimed.id, %error, "Look for a booking on a host's site");
                }
                Ok(()) => {}
            }
        }
        Ok(())
    }

    async fn look(&self, claimed: &Claimed) -> Result<(), Error> {
        let place = self
            .link
            .store
            .place_of(claimed.listing_id)
            .await?
            .filter(|place| {
                place.host_id == claimed.host_id && self.link.settings.on_for(place.host_id)
            });
        match (claimed.reservation_id, place) {
            (Some(reservation_id), Some(_)) => self.recheck(claimed, reservation_id).await,
            (None, Some(place)) => match self.find(claimed, place.place_id).await? {
                Some(reservation_id) => {
                    let found = self.link.client.reservation(reservation_id).await?;
                    if is_booked(&found) {
                        self.charge(claimed, &found).await?;
                    }
                    Ok(())
                }
                None => self.give_up_if_over(claimed).await,
            },
            (Some(_), None) => Ok(()),
            (None, None) => self.give_up_if_over(claimed).await,
        }
    }

    async fn give_up_if_over(&self, claimed: &Claimed) -> Result<(), Error> {
        if claimed.last_look {
            self.store.end(claimed.id).await?;
        }
        Ok(())
    }

    async fn recheck(&self, claimed: &Claimed, reservation_id: i64) -> Result<(), Error> {
        let found = self.link.client.reservation(reservation_id).await?;
        if found.status == ReservationStatus::Cancelled {
            if claimed.before_stay {
                self.fees.reverse(claimed.host_id, claimed.id).await?;
                self.store.end(claimed.id).await?;
            }
            return Ok(());
        }
        if is_booked(&found) {
            self.charge(claimed, &found).await?;
        }
        Ok(())
    }

    async fn find(&self, claimed: &Claimed, place_id: i64) -> Result<Option<i64>, Error> {
        let mut there = self
            .link
            .client
            .reservations_on(place_id, claimed.starts_on, claimed.ends_on)
            .await?;
        there.retain(|reservation| is_booked(reservation) && !came_from_a_channel(reservation));
        if there.is_empty() {
            return Ok(None);
        }
        let numbers: Vec<i64> = there.iter().map(|reservation| reservation.id).collect();
        let unused = self.link.store.unused_reservations(&numbers).await?;
        let guest = self
            .contacts
            .contact(claimed.guest_id)
            .await
            .map_err(Error::Contact)?;
        Ok(there
            .into_iter()
            .filter(|reservation| unused.contains(&reservation.id))
            .find(|reservation| {
                reservation
                    .guest
                    .as_ref()
                    .is_some_and(|theirs| is_same_guest(&guest, theirs))
            })
            .map(|reservation| reservation.id))
    }

    async fn charge(&self, claimed: &Claimed, found: &Reservation) -> Result<(), Error> {
        let total = found.total_cents.filter(|cents| *cents > 0);
        let Some(total_cents) = self.store.record(claimed.id, found.id, total).await? else {
            tracing::error!(
                site_booking_id = %claimed.id,
                reservation_id = found.id,
                "A booking on a host's site has no price or is already counted, so no fee was charged"
            );
            return Ok(());
        };
        self.fees
            .charge(claimed.host_id, claimed.id, total_cents, CURRENCY)
            .await?;
        Ok(())
    }
}

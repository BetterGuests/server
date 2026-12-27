use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use tokio::time::MissedTickBehavior;

use super::{Claimed, Error, Match, MatchedBy, PostgresStore, State};
use crate::direct_checkout::GuestContacts;
use crate::host_billing;
use crate::third_party_integrations::pms::GuestDetails;
use crate::third_party_integrations::repull::{
    self, Guest, Link, Reservation, ReservationStatus, came_from_a_channel,
};

const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(60);
const CURRENCY: &str = "usd";
const CLOCKS_MAY_DIFFER: TimeDelta = TimeDelta::minutes(5);

pub struct Service {
    store: Arc<PostgresStore>,
    pub(super) link: Arc<Link>,
    contacts: Arc<dyn GuestContacts>,
    fees: Arc<host_billing::Service>,
}

fn same(one: &str, other: &str) -> bool {
    let (one, other) = (one.trim().to_lowercase(), other.trim().to_lowercase());
    !one.is_empty() && one == other
}

pub(super) fn matched_by(ours: &GuestDetails, theirs: &Guest) -> Option<MatchedBy> {
    if same(&ours.email, &theirs.email) {
        Some(MatchedBy::Email)
    } else if same(&ours.first_name, &theirs.first_name) && same(&ours.last_name, &theirs.last_name)
    {
        Some(MatchedBy::Name)
    } else {
        None
    }
}

fn made_at(reservation: &Reservation) -> Option<DateTime<Utc>> {
    reservation.booked_at.or(reservation.first_seen_at)
}

pub(super) fn was_made_before(made: DateTime<Utc>, sent: DateTime<Utc>) -> bool {
    if made.time() == NaiveTime::MIN {
        made.date_naive() < sent.date_naive()
    } else {
        made < sent - CLOCKS_MAY_DIFFER
    }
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

fn is_gone(error: &Error) -> bool {
    matches!(
        error,
        Error::PropertySystem(repull::Error::NotFound | repull::Error::ListingInactive)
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
                    if is_gone(&error) {
                        if claimed.state == State::Opened {
                            self.give_up_if_over(&claimed).await?;
                        }
                        self.store.finish_look(&claimed).await?;
                    }
                }
                Ok(()) => self.store.finish_look(&claimed).await?,
            }
        }
        Ok(())
    }

    async fn look(&self, claimed: &Claimed) -> Result<(), Error> {
        if claimed.state == State::Denied {
            self.fees.reverse(claimed.host_id, claimed.id).await?;
            return Ok(());
        }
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
                Some(found) => self.settle(claimed, &found).await,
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
            if claimed.before_stay || claimed.state == State::Asked {
                self.fees.reverse(claimed.host_id, claimed.id).await?;
                self.store.end(claimed.id).await?;
            }
            return Ok(());
        }
        if is_booked(&found) {
            let known = Match {
                reservation: found,
                by: MatchedBy::Name,
                sure: false,
            };
            self.settle(claimed, &known).await?;
        }
        Ok(())
    }

    async fn find(&self, claimed: &Claimed, place_id: i64) -> Result<Option<Match>, Error> {
        let mut there = self
            .link
            .client
            .reservations_near(place_id, claimed.starts_on)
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
        let mut likely: Vec<(MatchedBy, bool, i64, i64)> = there
            .iter()
            .filter(|reservation| unused.contains(&reservation.id))
            .filter_map(|reservation| {
                let by = matched_by(&guest, reservation.guest.as_ref()?)?;
                let moved = (reservation.check_in, reservation.check_out)
                    != (claimed.starts_on, claimed.ends_on);
                let days_off = (reservation.check_in - claimed.starts_on).num_days().abs();
                (by == MatchedBy::Email || !moved).then_some((by, moved, days_off, reservation.id))
            })
            .collect();
        likely.sort_unstable();
        for (by, _, _, reservation_id) in likely {
            let reservation = self.link.client.reservation(reservation_id).await?;
            let made = made_at(&reservation);
            if !is_booked(&reservation)
                || made.is_some_and(|made| was_made_before(made, claimed.sent_at))
            {
                continue;
            }
            let after_we_sent_them =
                reservation.booked_at.is_some() || (made.is_some() && claimed.watched);
            return Ok(Some(Match {
                reservation,
                by,
                sure: by == MatchedBy::Email && after_we_sent_them,
            }));
        }
        Ok(None)
    }

    async fn settle(&self, claimed: &Claimed, found: &Match) -> Result<(), Error> {
        let reservation = &found.reservation;
        let Some(kept) = self
            .store
            .record_match(claimed.id, found, made_at(reservation))
            .await?
        else {
            tracing::warn!(
                site_booking_id = %claimed.id,
                reservation_id = reservation.id,
                "A booking on a host's site is already counted or was just answered"
            );
            return Ok(());
        };
        if kept.state != State::Booked {
            return Ok(());
        }
        let Some(total_cents) = kept.total_cents else {
            tracing::error!(
                site_booking_id = %claimed.id,
                reservation_id = reservation.id,
                "A booking on a host's site has no price, so no fee was charged"
            );
            return Ok(());
        };
        let Some(cleaning_cents) = kept.cleaning_cents else {
            tracing::warn!(
                site_booking_id = %claimed.id,
                reservation_id = reservation.id,
                "A booking on a host's site has no known cleaning fee, so the team must add it before the fee"
            );
            return Ok(());
        };
        self.fees
            .charge(
                claimed.host_id,
                claimed.id,
                total_cents - cleaning_cents,
                CURRENCY,
            )
            .await?;
        Ok(())
    }
}

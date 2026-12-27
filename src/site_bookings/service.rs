use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use super::readers::{Place, Readers};
use super::{
    Claimed, Error, Match, MatchedBy, PostgresStore, Reservation, ReservationId, Standing, State,
};
use crate::direct_checkout::GuestContacts;
use crate::host_billing;
use crate::third_party_integrations::pms::{self, GuestDetails};
use crate::third_party_integrations::repull;

const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(60);
const CURRENCY: &str = "usd";
const CLOCKS_MAY_DIFFER: TimeDelta = TimeDelta::minutes(5);

pub struct Service {
    store: Arc<PostgresStore>,
    pub(super) readers: Readers,
    contacts: Arc<dyn GuestContacts>,
    fees: Arc<host_billing::Service>,
}

fn same(one: &str, other: &str) -> bool {
    let (one, other) = (one.trim().to_lowercase(), other.trim().to_lowercase());
    !one.is_empty() && one == other
}

pub(super) fn matched_by(ours: &GuestDetails, theirs: &GuestDetails) -> Option<MatchedBy> {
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

pub(super) fn trying_again_soon_is_no_use(error: &Error) -> bool {
    match error {
        Error::PropertySystem(error) => matches!(
            error,
            repull::Error::NotFound | repull::Error::ListingInactive
        ),
        Error::Hospitable(error) => matches!(
            error.kind(),
            pms::Error::CredentialsRefused
                | pms::Error::SignInExpired
                | pms::Error::UnknownProvider
        ),
        _ => false,
    }
}

impl Service {
    pub fn new(
        store: Arc<PostgresStore>,
        readers: Readers,
        contacts: Arc<dyn GuestContacts>,
        fees: Arc<host_billing::Service>,
    ) -> Self {
        Self {
            store,
            readers,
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
                    if trying_again_soon_is_no_use(&error) {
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
        if let Some(id) = &claimed.reservation_id {
            return self.recheck(claimed, id).await;
        }
        let found = match self
            .readers
            .place_of(claimed.host_id, claimed.listing_id)
            .await?
        {
            Some(place) => self.find(claimed, &place).await?,
            None => None,
        };
        match found {
            Some(found) => self.settle(claimed, &found).await,
            None => self.give_up_if_over(claimed).await,
        }
    }

    async fn give_up_if_over(&self, claimed: &Claimed) -> Result<(), Error> {
        if claimed.last_look {
            self.store.end(claimed.id).await?;
        }
        Ok(())
    }

    async fn recheck(&self, claimed: &Claimed, id: &ReservationId) -> Result<(), Error> {
        let Some(found) = self
            .readers
            .again(claimed.host_id, claimed.listing_id, id)
            .await?
        else {
            tracing::warn!(site_booking_id = %claimed.id, "A booking on a host's site can no longer be read");
            return Ok(());
        };
        if found.standing == Standing::Cancelled {
            if claimed.before_stay || claimed.state == State::Asked {
                self.fees.reverse(claimed.host_id, claimed.id).await?;
                self.store.end(claimed.id).await?;
            }
            return Ok(());
        }
        if found.standing == Standing::Booked {
            let known = Match {
                reservation: found,
                by: MatchedBy::Name,
                sure: false,
            };
            self.settle(claimed, &known).await?;
        }
        Ok(())
    }

    async fn find(&self, claimed: &Claimed, place: &Place) -> Result<Option<Match>, Error> {
        let mut there = self
            .readers
            .near(claimed.host_id, place, claimed.starts_on)
            .await?;
        there.retain(|reservation| {
            reservation.standing == Standing::Booked && reservation.on_the_hosts_site
        });
        if there.is_empty() {
            return Ok(None);
        }
        let unused = self.unused(claimed.listing_id, place, &there).await?;
        let guest = self
            .contacts
            .contact(claimed.guest_id)
            .await
            .map_err(Error::Contact)?;
        let mut likely: Vec<(MatchedBy, bool, i64, &ReservationId)> = there
            .iter()
            .filter(|reservation| unused.contains(&reservation.id))
            .filter_map(|reservation| {
                let by = matched_by(&guest, reservation.guest.as_ref()?)?;
                let moved = (reservation.check_in, reservation.check_out)
                    != (claimed.starts_on, claimed.ends_on);
                let days_off = (reservation.check_in - claimed.starts_on).num_days().abs();
                (by == MatchedBy::Email || !moved).then_some((by, moved, days_off, &reservation.id))
            })
            .collect();
        likely.sort_unstable();
        for (by, _, _, reservation_id) in likely {
            let Some(reservation) = self
                .readers
                .again(claimed.host_id, claimed.listing_id, reservation_id)
                .await?
            else {
                continue;
            };
            let made = made_at(&reservation);
            if reservation.standing != Standing::Booked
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

    async fn unused(
        &self,
        listing_id: Uuid,
        place: &Place,
        there: &[Reservation],
    ) -> Result<Vec<ReservationId>, Error> {
        match place {
            Place::Repull(link, _) => {
                let numbers: Vec<i64> = there
                    .iter()
                    .filter_map(|reservation| match reservation.id {
                        ReservationId::Repull(id) => Some(id),
                        ReservationId::Hospitable(_) => None,
                    })
                    .collect();
                let unused = link.store.unused_reservations(&numbers).await?;
                Ok(unused.into_iter().map(ReservationId::Repull).collect())
            }
            Place::Hospitable(_) => {
                let unused = self.store.unused_on_hospitable(listing_id, there).await?;
                Ok(unused.into_iter().map(ReservationId::Hospitable).collect())
            }
        }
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
                reservation_id = %reservation.id,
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
                reservation_id = %reservation.id,
                "A booking on a host's site has no price, so no fee was charged"
            );
            return Ok(());
        };
        let Some(cleaning_cents) = kept.cleaning_cents else {
            tracing::warn!(
                site_booking_id = %claimed.id,
                reservation_id = %reservation.id,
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

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, NaiveTime, TimeDelta, Utc};
use tokio::time::MissedTickBehavior;

use super::{Claimed, Error, KnownEmails, Match, MatchedBy, PostgresStore, State};
use crate::direct_checkout::GuestContacts;
use crate::host_billing;
use crate::third_party_integrations::pms::{
    self, GuestDetails, HospitableBookings, SiteReservationStatus,
};

const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(60);
const CURRENCY: &str = "usd";
const CLOCKS_MAY_DIFFER: TimeDelta = TimeDelta::minutes(5);

pub struct Service {
    store: Arc<PostgresStore>,
    hospitable: HospitableBookings,
    contacts: Arc<dyn GuestContacts>,
    fees: Arc<host_billing::Service>,
}

fn same(one: &str, other: &str) -> bool {
    let (one, other) = (one.trim().to_lowercase(), other.trim().to_lowercase());
    !one.is_empty() && one == other
}

pub(super) fn matched_by(
    ours: &GuestDetails,
    known: &KnownEmails,
    theirs: &GuestDetails,
) -> Option<MatchedBy> {
    let one_of = |emails: &[String]| emails.iter().any(|email| same(email, &theirs.email));
    if same(&ours.email, &theirs.email) || one_of(&known.sent) {
        Some(MatchedBy::Email)
    } else if one_of(&known.from_before) {
        Some(MatchedBy::EmailFromBefore)
    } else if same(&ours.first_name, &theirs.first_name) && same(&ours.last_name, &theirs.last_name)
    {
        Some(MatchedBy::Name)
    } else {
        None
    }
}

pub(super) fn was_made_before(made: DateTime<Utc>, sent: DateTime<Utc>) -> bool {
    if made.time() == NaiveTime::MIN {
        made.date_naive() < sent.date_naive()
    } else {
        made < sent - CLOCKS_MAY_DIFFER
    }
}

pub(super) fn trying_again_soon_is_no_use(error: &Error) -> bool {
    matches!(
        error,
        Error::Hospitable(error) if matches!(
            error.kind(),
            pms::Error::CredentialsRefused
                | pms::Error::SignInExpired
                | pms::Error::UnknownProvider
        )
    )
}

impl Service {
    pub fn new(
        store: Arc<PostgresStore>,
        hospitable: HospitableBookings,
        contacts: Arc<dyn GuestContacts>,
        fees: Arc<host_billing::Service>,
    ) -> Self {
        Self {
            store,
            hospitable,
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
        self.store.forget_sent_emails().await?;
        while let Some(claimed) = self.store.claim().await? {
            match self.look(&claimed).await {
                Err(error @ Error::Database { .. }) => return Err(error),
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
            .hospitable
            .property_of(claimed.host_id, claimed.listing_id)
            .await?
        {
            Some(property_id) => self.find(claimed, &property_id).await?,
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

    async fn recheck(&self, claimed: &Claimed, id: &str) -> Result<(), Error> {
        let Some(found) = self.hospitable.reservation(claimed.host_id, id).await? else {
            tracing::warn!(site_booking_id = %claimed.id, "A booking on a host's site can no longer be read");
            return Ok(());
        };
        if found.status == SiteReservationStatus::Cancelled {
            if claimed.before_stay || claimed.state == State::Asked {
                self.fees.reverse(claimed.host_id, claimed.id).await?;
                self.store.end(claimed.id).await?;
            }
            return Ok(());
        }
        if found.status == SiteReservationStatus::Accepted {
            let used_email = found.guest.as_ref().map(|guest| guest.email.clone());
            let known = Match {
                reservation: found,
                by: MatchedBy::Name,
                sure: false,
            };
            self.settle(claimed, &known).await?;
            if let Some(email) = used_email {
                self.store.remember_email(claimed.id, &email).await?;
            }
        }
        Ok(())
    }

    async fn find(&self, claimed: &Claimed, property_id: &str) -> Result<Option<Match>, Error> {
        let mut there = self
            .hospitable
            .near(claimed.host_id, property_id, claimed.starts_on)
            .await?;
        there.retain(|reservation| {
            reservation.status == SiteReservationStatus::Accepted && reservation.on_the_hosts_site
        });
        if there.is_empty() {
            return Ok(None);
        }
        let unused = self
            .store
            .unused_on_hospitable(claimed.listing_id, &there)
            .await?;
        let guest = self
            .contacts
            .contact(claimed.guest_id)
            .await
            .map_err(Error::Contact)?;
        let known = self.store.known_emails(claimed.id).await?;
        let mut likely: Vec<(MatchedBy, bool, i64, &String)> = there
            .iter()
            .filter(|reservation| unused.contains(&reservation.id))
            .filter_map(|reservation| {
                let by = matched_by(&guest, &known, reservation.guest.as_ref()?)?;
                let moved = (reservation.check_in, reservation.check_out)
                    != (claimed.starts_on, claimed.ends_on);
                let days_off = (reservation.check_in - claimed.starts_on).num_days().abs();
                (by != MatchedBy::Name || !moved).then_some((by, moved, days_off, &reservation.id))
            })
            .collect();
        likely.sort_unstable();
        for (by, moved, _, reservation_id) in likely {
            let Some(reservation) = self
                .hospitable
                .reservation(claimed.host_id, reservation_id)
                .await?
            else {
                continue;
            };
            let made = reservation.booked_at;
            if reservation.status != SiteReservationStatus::Accepted
                || made.is_some_and(|made| was_made_before(made, claimed.sent_at))
            {
                continue;
            }
            return Ok(Some(Match {
                reservation,
                by,
                sure: made.is_some()
                    && match by {
                        MatchedBy::Email => true,
                        MatchedBy::EmailFromBefore => !moved,
                        MatchedBy::Name => false,
                    },
            }));
        }
        Ok(None)
    }

    async fn settle(&self, claimed: &Claimed, found: &Match) -> Result<(), Error> {
        let reservation = &found.reservation;
        let Some(kept) = self.store.record_match(claimed.id, found).await? else {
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
        if let Some(guest) = &reservation.guest {
            self.store
                .note_booking_email(claimed.id, &guest.email)
                .await?;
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

use std::sync::Arc;

use chrono::NaiveDate;
use uuid::Uuid;

use super::{Error, Reservation, ReservationId, Standing};
use crate::third_party_integrations::pms::{
    GuestDetails, HospitableBookings, SiteReservation, SiteReservationStatus,
};
use crate::third_party_integrations::repull::{self, Link, ReservationStatus, came_from_a_channel};

pub struct Readers {
    pub repull: Option<Arc<Link>>,
    pub hospitable: HospitableBookings,
}

pub enum Place {
    Repull(Arc<Link>, i64),
    Hospitable(String),
}

impl From<repull::Reservation> for Reservation {
    fn from(there: repull::Reservation) -> Self {
        Self {
            id: ReservationId::Repull(there.id),
            on_the_hosts_site: !came_from_a_channel(&there),
            standing: match there.status {
                ReservationStatus::Confirmed | ReservationStatus::Completed => Standing::Booked,
                ReservationStatus::Cancelled => Standing::Cancelled,
                _ => Standing::Other,
            },
            check_in: there.check_in,
            check_out: there.check_out,
            guest: there.guest.map(|guest| GuestDetails {
                first_name: guest.first_name,
                last_name: guest.last_name,
                email: guest.email,
                phone: String::new(),
            }),
            total_cents: there.total_cents,
            cleaning_cents: there.cleaning_cents,
            fees_listed: there.fees_listed,
            confirmation_code: there.confirmation_code,
            pms_reservation_id: there.pms_reservation_id,
            booked_at: there.booked_at,
            first_seen_at: there.first_seen_at,
        }
    }
}

impl From<SiteReservation> for Reservation {
    fn from(there: SiteReservation) -> Self {
        Self {
            id: ReservationId::Hospitable(there.id),
            on_the_hosts_site: there.on_the_hosts_site,
            standing: match there.status {
                SiteReservationStatus::Accepted => Standing::Booked,
                SiteReservationStatus::Cancelled => Standing::Cancelled,
                SiteReservationStatus::Other => Standing::Other,
            },
            check_in: there.check_in,
            check_out: there.check_out,
            guest: there.guest,
            total_cents: there.total_cents,
            cleaning_cents: there.cleaning_cents,
            fees_listed: there.fees_listed,
            confirmation_code: there.confirmation_code,
            pms_reservation_id: None,
            booked_at: there.booked_at,
            first_seen_at: None,
        }
    }
}

impl Readers {
    async fn repull_place(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Option<(&Arc<Link>, i64)>, Error> {
        let Some(link) = self
            .repull
            .as_ref()
            .filter(|link| link.settings.on_for(host_id))
        else {
            return Ok(None);
        };
        let place = link.store.place_of(listing_id).await?;
        Ok(place
            .filter(|place| place.host_id == host_id)
            .map(|place| (link, place.place_id)))
    }

    pub async fn place_of(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<Place>, Error> {
        if let Some((link, place_id)) = self.repull_place(host_id, listing_id).await? {
            return Ok(Some(Place::Repull(link.clone(), place_id)));
        }
        let property = self.hospitable.property_of(host_id, listing_id).await?;
        Ok(property.map(Place::Hospitable))
    }

    pub async fn near(
        &self,
        host_id: Uuid,
        place: &Place,
        arrival: NaiveDate,
    ) -> Result<Vec<Reservation>, Error> {
        Ok(match place {
            Place::Repull(link, place_id) => {
                let there = link.client.reservations_near(*place_id, arrival).await?;
                there.into_iter().map(Reservation::from).collect()
            }
            Place::Hospitable(property_id) => {
                let there = self.hospitable.near(host_id, property_id, arrival).await?;
                there.into_iter().map(Reservation::from).collect()
            }
        })
    }

    pub async fn again(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        id: &ReservationId,
    ) -> Result<Option<Reservation>, Error> {
        match id {
            ReservationId::Repull(id) => {
                let Some((link, _)) = self.repull_place(host_id, listing_id).await? else {
                    return Ok(None);
                };
                Ok(Some(link.client.reservation(*id).await?.into()))
            }
            ReservationId::Hospitable(id) => Ok(self
                .hospitable
                .reservation(host_id, id)
                .await?
                .map(Reservation::from)),
        }
    }
}

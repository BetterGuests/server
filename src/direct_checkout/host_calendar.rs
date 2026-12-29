use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{Days, NaiveDate, Utc};
use serde::Serialize;
use tokio::time::Instant;
use uuid::Uuid;

use super::{Error, HostRules, StayDay, StayRules};
use crate::availability;
use crate::bookings::MAX_DAYS_AHEAD;
use crate::stays::Clock;
use crate::third_party_integrations::pms::{
    self, AirbnbRate, CalendarDay, HospitableBookings, NightState, PropertyLinks, ProviderName,
    check_stay,
};

const FRESH: Duration = Duration::from_secs(120);
const REST_AFTER_FAILURE: Duration = Duration::from_secs(30);
const LONGEST_READ: Duration = Duration::from_secs(8);
const RATE_FRESH: Duration = Duration::from_secs(900);
const LONGEST_RATE_READ: Duration = Duration::from_secs(4);
const MOST_KEPT: usize = 2000;

type Kept<T> = Option<(Instant, Option<T>)>;
type Slot<T> = Arc<tokio::sync::Mutex<Kept<T>>>;
type Slots<T> = Mutex<HashMap<Uuid, Slot<T>>>;

fn slot<T>(slots: &Slots<T>, listing_id: Uuid) -> Slot<T> {
    let mut kept = slots.lock().unwrap_or_else(PoisonError::into_inner);
    if kept.len() >= MOST_KEPT && !kept.contains_key(&listing_id) {
        kept.clear();
    }
    kept.entry(listing_id)
        .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(None)))
        .clone()
}

pub struct HostCalendars {
    links: Arc<dyn PropertyLinks>,
    bookings: HospitableBookings,
    kept: Slots<Arc<Vec<CalendarDay>>>,
    rates: Slots<AirbnbRate>,
    now: Clock,
}

pub(super) enum HostCalendar {
    NotConnected,
    Unread,
    Read(Arc<Vec<CalendarDay>>),
}

impl HostCalendars {
    pub fn new(links: Arc<dyn PropertyLinks>, bookings: HospitableBookings) -> Self {
        Self {
            links,
            bookings,
            kept: Mutex::default(),
            rates: Mutex::default(),
            now: Arc::new(Utc::now),
        }
    }

    pub fn with_clock(mut self, now: Clock) -> Self {
        self.now = now;
        self
    }

    pub(super) async fn read(&self, listing_id: Uuid) -> Result<HostCalendar, pms::Error> {
        let linked = self.links.property_for(listing_id).await?;
        let Some(linked) = linked.filter(|linked| linked.provider == ProviderName::HOSPITABLE)
        else {
            return Ok(HostCalendar::NotConnected);
        };
        let slot = slot(&self.kept, listing_id);
        let mut kept = slot.lock().await;
        let known = kept
            .as_ref()
            .filter(|(until, _)| Instant::now() < *until)
            .map(|(_, days)| days.clone());
        let days = match known {
            Some(days) => days,
            None => {
                let first = (self.now)().date_naive() - Days::new(1);
                let last = first + Days::new(MAX_DAYS_AHEAD);
                let reading =
                    self.bookings
                        .calendar(linked.host_id, &linked.property_id, first, last);
                let days = match tokio::time::timeout(LONGEST_READ, reading).await {
                    Ok(Ok(days)) => Some(Arc::new(days)),
                    Ok(Err(error)) => {
                        tracing::warn!(%listing_id, %error, "Could not read the host's Hospitable calendar");
                        None
                    }
                    Err(_) => {
                        tracing::warn!(%listing_id, "Hospitable took too long to send the host's calendar");
                        None
                    }
                };
                let rest = if days.is_some() {
                    FRESH
                } else {
                    REST_AFTER_FAILURE
                };
                *kept = Some((Instant::now() + rest, days.clone()));
                days
            }
        };
        Ok(days.map_or(HostCalendar::Unread, HostCalendar::Read))
    }

    async fn airbnb(&self, listing_id: Uuid) -> Option<AirbnbRate> {
        let linked = match self.links.property_for(listing_id).await {
            Ok(linked) => linked?,
            Err(error) => {
                tracing::warn!(%listing_id, %error, "Could not look up the place's Hospitable link");
                return None;
            }
        };
        if linked.provider != ProviderName::HOSPITABLE {
            return None;
        }
        let slot = slot(&self.rates, listing_id);
        let mut kept = slot.lock().await;
        if let Some((until, rate)) = kept.as_ref()
            && Instant::now() < *until
        {
            return rate.clone();
        }
        let reading = self
            .bookings
            .airbnb_rate(linked.host_id, &linked.property_id);
        let (rate, rest) = match tokio::time::timeout(LONGEST_RATE_READ, reading).await {
            Ok(Ok(rate)) => (rate, RATE_FRESH),
            Ok(Err(error)) => {
                tracing::warn!(%listing_id, %error, "Could not read the place's Airbnb price");
                (None, REST_AFTER_FAILURE)
            }
            Err(_) => {
                tracing::warn!(%listing_id, "Hospitable took too long to send the Airbnb price");
                (None, REST_AFTER_FAILURE)
            }
        };
        *kept = Some((Instant::now() + rest, rate.clone()));
        rate
    }

    async fn awaits_calendar(&self, listing_id: Uuid) -> Result<bool, Error> {
        self.links
            .awaits_calendar(listing_id)
            .await
            .map_err(Error::Other)
    }

    pub(super) async fn days(&self, listing_id: Uuid) -> Option<Arc<Vec<CalendarDay>>> {
        match self.read(listing_id).await {
            Ok(HostCalendar::Read(days)) => Some(days),
            Ok(HostCalendar::NotConnected | HostCalendar::Unread) => None,
            Err(error) => {
                tracing::warn!(%listing_id, %error, "Could not look up the host's Hospitable calendar");
                None
            }
        }
    }
}

pub(super) fn follow_the_calendar(
    listing_id: Uuid,
    days: &[CalendarDay],
    starts_on: NaiveDate,
    ends_on: NaiveDate,
) -> Result<(), Error> {
    check_stay(days, starts_on, ends_on).map_err(|refusal| {
        tracing::info!(
            %listing_id,
            %starts_on,
            %ends_on,
            reason = %refusal,
            "The host's Hospitable calendar does not allow this stay"
        );
        match refusal {
            pms::Error::DatesUnavailable => Error::DatesUnavailable,
            pms::Error::AgainstRule(rule) => Error::AgainstRule(rule),
            other => Error::Other(other),
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NightWord {
    Open,
    Booked,
    ShortNotice,
    NotOpenYet,
    Closed,
}

impl From<NightState> for NightWord {
    fn from(night: NightState) -> Self {
        match night {
            NightState::Open => Self::Open,
            NightState::Booked => Self::Booked,
            NightState::ShortNotice => Self::ShortNotice,
            NightState::NotOpenYet => Self::NotOpenYet,
            NightState::Closed => Self::Closed,
        }
    }
}

pub struct HostRulesService {
    published: Arc<dyn availability::Reader>,
    calendars: Arc<HostCalendars>,
}

impl HostRulesService {
    pub fn new(published: Arc<dyn availability::Reader>, calendars: Arc<HostCalendars>) -> Self {
        Self {
            published,
            calendars,
        }
    }
}

#[async_trait]
impl HostRules for HostRulesService {
    async fn rules(&self, listing_id: Uuid) -> Result<StayRules, Error> {
        match self.published.booked_ranges(listing_id).await {
            Ok(_) => {}
            Err(availability::Error::ListingNotFound) => return Err(Error::ListingNotFound),
            Err(availability::Error::Database(context, error)) => {
                return Err(Error::Database(context, error));
            }
        }
        let (calendar, airbnb) = tokio::join!(
            self.calendars.read(listing_id),
            self.calendars.airbnb(listing_id)
        );
        let days = match calendar.map_err(Error::Other)? {
            HostCalendar::NotConnected => {
                return Ok(StayRules {
                    awaits_calendar: self.calendars.awaits_calendar(listing_id).await?,
                    ..StayRules::default()
                });
            }
            HostCalendar::Unread => Arc::default(),
            HostCalendar::Read(days) => days,
        };
        let currency = days
            .iter()
            .map(|day| day.currency.clone())
            .find(|currency| !currency.is_empty())
            .unwrap_or_default();
        let days = days
            .iter()
            .map(|day| StayDay {
                date: day.date,
                night: day.night.into(),
                minimum_nights: day.minimum_nights,
                arrivals: day.arrivals,
                departures: day.departures,
                price_cents: day.price_cents.filter(|_| day.currency == currency),
            })
            .collect();
        Ok(StayRules {
            connected: true,
            awaits_calendar: false,
            currency,
            days,
            airbnb,
        })
    }
}

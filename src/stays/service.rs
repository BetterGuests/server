use std::sync::Arc;

use chrono::{DateTime, NaiveDate, NaiveDateTime, Offset, TimeDelta, TimeZone, Utc};
use chrono_tz::Tz;
use uuid::Uuid;

use super::{
    ArrivalGuide, CHECK_OUT_LEAD_TIME, Clock, EARLIEST_CHECK_IN_TIME, EARLIEST_CHECK_OUT_TIME,
    Error, GuideInput, GuideStore, LATEST_CHECK_IN_TIME, LATEST_CHECK_OUT_TIME, Nudger, Phase,
    Record, Role, STATUS_AWAITING_PAYMENT, STATUS_COMPLETED, STATUS_CONFIRMED, STATUS_PENDING,
    STATUS_REQUESTED, StayStore, View, arrival_opens_at,
};
use crate::contact_info;

const SUPPORTED_TIME_ZONES: [&str; 7] = [
    "America/New_York",
    "America/Chicago",
    "America/Denver",
    "America/Phoenix",
    "America/Los_Angeles",
    "America/Anchorage",
    "Pacific/Honolulu",
];
const MAX_INSTRUCTION_CHARS: usize = 4000;
const MAX_ENTRY_CODE_CHARS: usize = 60;
const MAX_WIFI_CHARS: usize = 100;
const MAX_CHECKOUT_CHARS: usize = 2000;
const COMPLETION_BATCH_SIZE: i32 = 200;
const COMPLETION_BATCH_ATTEMPTS: usize = 10;

pub struct StayService {
    store: Arc<dyn StayStore>,
    guides: Arc<dyn GuideStore>,
    nudger: Option<Arc<dyn Nudger>>,
    now: Clock,
}

fn zone(time_zone: &str) -> Result<Tz, Error> {
    if time_zone.is_empty() {
        return Ok(Tz::UTC);
    }
    time_zone
        .parse()
        .map_err(|_| Error::UnknownTimeZone(time_zone.to_owned()))
}

pub fn date_in(moment: DateTime<Utc>, time_zone: &str) -> Result<NaiveDate, Error> {
    Ok(moment.with_timezone(&zone(time_zone)?).date_naive())
}

fn offset_at(zone: Tz, utc: NaiveDateTime) -> TimeDelta {
    TimeDelta::seconds(i64::from(
        zone.offset_from_utc_datetime(&utc).fix().local_minus_utc(),
    ))
}

fn clock_time(value: &str) -> Option<(u32, u32)> {
    let (hour, minute) = value.split_once(':')?;
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !(1..=2).contains(&hour.len()) || minute.len() != 2 || !digits(hour) || !digits(minute) {
        return None;
    }
    let hour: u32 = hour.parse().ok()?;
    let minute: u32 = minute.parse().ok()?;
    (hour < 24 && minute < 60).then_some((hour, minute))
}

pub fn moment(date: NaiveDate, time_of_day: &str, time_zone: &str) -> Result<DateTime<Utc>, Error> {
    let zone = zone(time_zone)?;
    let wall = clock_time(time_of_day)
        .and_then(|(hour, minute)| date.and_hms_opt(hour, minute, 0))
        .ok_or(Error::UnknownTimeOfDay)?;
    let first = offset_at(zone, wall);
    let utc = if first.is_zero() {
        wall
    } else {
        wall - offset_at(zone, wall - first)
    };
    Ok(utc.and_utc())
}

impl StayService {
    pub fn new(store: Arc<dyn StayStore>, guides: Arc<dyn GuideStore>) -> Self {
        Self::with_clock(store, guides, Arc::new(Utc::now))
    }

    pub fn with_clock(store: Arc<dyn StayStore>, guides: Arc<dyn GuideStore>, now: Clock) -> Self {
        Self {
            store,
            guides,
            nudger: None,
            now,
        }
    }

    pub fn with_nudger(mut self, nudger: Arc<dyn Nudger>) -> Self {
        self.nudger = Some(nudger);
        self
    }

    pub async fn stay(&self, actor_id: Uuid, booking_id: Uuid) -> Result<View, Error> {
        let record = self.store.stay(actor_id, booking_id).await?;
        view_of(record, actor_id, (self.now)())
    }

    pub async fn check_in(&self, actor_id: Uuid, booking_id: Uuid) -> Result<View, Error> {
        let view = self.stay(actor_id, booking_id).await?;
        if view.role != Role::Guest {
            return Err(Error::GuestOnly);
        }
        if view.checked_in_at.is_some() {
            return Ok(view);
        }
        if !view.can_check_in {
            return Err(Error::CheckInClosed);
        }
        self.store
            .check_in(actor_id, booking_id, (self.now)())
            .await?;
        self.nudge();
        self.stay(actor_id, booking_id).await
    }

    pub async fn check_out(&self, actor_id: Uuid, booking_id: Uuid) -> Result<View, Error> {
        let view = self.stay(actor_id, booking_id).await?;
        if view.role != Role::Guest {
            return Err(Error::GuestOnly);
        }
        if view.checked_out_at.is_some() {
            return Ok(view);
        }
        if !view.can_check_out {
            return Err(Error::CheckOutClosed);
        }
        self.store
            .check_out(actor_id, booking_id, (self.now)())
            .await?;
        self.complete_finished().await?;
        self.nudge();
        self.stay(actor_id, booking_id).await
    }

    pub async fn complete_finished(&self) -> Result<i64, Error> {
        let mut total = 0;
        for _ in 0..COMPLETION_BATCH_ATTEMPTS {
            let completed = self
                .store
                .complete_finished(COMPLETION_BATCH_SIZE)
                .await
                .map_err(|error| Error::Completion(Box::new(error)))?;
            total += completed;
            if completed < i64::from(COMPLETION_BATCH_SIZE) {
                break;
            }
        }
        Ok(total)
    }

    pub async fn guide(&self, host_id: Uuid, listing_id: Uuid) -> Result<ArrivalGuide, Error> {
        self.guides.guide(host_id, listing_id).await
    }

    pub async fn save_guide(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        input: GuideInput,
    ) -> Result<ArrivalGuide, Error> {
        let input = clean_guide(input)?;
        self.guides
            .save_guide(host_id, listing_id, &input, (self.now)())
            .await?;
        self.nudge();
        self.guides.guide(host_id, listing_id).await
    }

    fn nudge(&self) {
        if let Some(nudger) = &self.nudger {
            nudger.nudge();
        }
    }
}

fn view_of(record: Record, actor_id: Uuid, now: DateTime<Utc>) -> Result<View, Error> {
    let check_in_at = moment(
        record.starts_on,
        &record.schedule.check_in_time,
        &record.schedule.time_zone,
    )?;
    let check_out_at = moment(
        record.ends_on,
        &record.schedule.check_out_time,
        &record.schedule.time_zone,
    )?;
    let role = if record.host_id == actor_id {
        Role::Host
    } else {
        Role::Guest
    };
    let arrival_opens_at = arrival_opens_at(check_in_at, record.approved_at);
    let check_out_opens_at = check_out_at - CHECK_OUT_LEAD_TIME;
    let phase = match record.status.as_str() {
        STATUS_AWAITING_PAYMENT | STATUS_REQUESTED | STATUS_PENDING => Phase::AwaitingConfirmation,
        STATUS_COMPLETED => Phase::Completed,
        STATUS_CONFIRMED => {
            if record.checked_out_at.is_some() || now >= check_out_at {
                Phase::CheckedOut
            } else if record.checked_in_at.is_some() {
                Phase::CheckedIn
            } else if now >= check_in_at {
                Phase::CheckInOpen
            } else if now >= arrival_opens_at {
                Phase::ArrivalReady
            } else {
                Phase::Upcoming
            }
        }
        _ => Phase::Cancelled,
    };
    let is_guest = role == Role::Guest;
    let arrival_visible = record.status == STATUS_CONFIRMED
        && !record.payment_due
        && record.checked_out_at.is_none()
        && now >= arrival_opens_at
        && now < check_out_at;
    let address_visible = !record.payment_due
        && (record.status == STATUS_CONFIRMED || record.status == STATUS_COMPLETED);
    Ok(View {
        booking_id: record.booking_id,
        listing_id: record.listing_id,
        listing_title: record.listing_title,
        role,
        phase,
        starts_on: record.starts_on.format("%Y-%m-%d").to_string(),
        ends_on: record.ends_on.format("%Y-%m-%d").to_string(),
        check_in_at,
        check_out_at,
        arrival_opens_at,
        check_out_opens_at,
        schedule: record.schedule,
        checked_in_at: record.checked_in_at,
        checked_out_at: record.checked_out_at,
        can_check_in: is_guest && phase == Phase::CheckInOpen && !record.payment_due,
        can_check_out: is_guest && phase == Phase::CheckedIn && now >= check_out_opens_at,
        arrival: record.arrival.filter(|_| !is_guest || arrival_visible),
        address: Some(record.address).filter(|_| !is_guest || address_visible),
    })
}

fn invalid(message: impl Into<String>) -> Error {
    Error::InvalidGuide(message.into())
}

pub(super) fn clean_guide(mut input: GuideInput) -> Result<GuideInput, Error> {
    let schedule = &mut input.schedule;
    schedule.check_in_time = schedule.check_in_time.trim().to_owned();
    schedule.check_out_time = schedule.check_out_time.trim().to_owned();
    for value in [&schedule.check_in_time, &schedule.check_out_time] {
        let padded = clock_time(value)
            .is_some_and(|(hour, minute)| format!("{hour:02}:{minute:02}") == *value);
        if !padded {
            return Err(invalid("check-in and check-out times must look like 16:00"));
        }
    }
    let check_in = schedule.check_in_time.as_str();
    if !(EARLIEST_CHECK_IN_TIME..=LATEST_CHECK_IN_TIME).contains(&check_in) {
        return Err(invalid("check-in must start between 2:00 PM and 6:00 PM"));
    }
    let check_out = schedule.check_out_time.as_str();
    if !(EARLIEST_CHECK_OUT_TIME..=LATEST_CHECK_OUT_TIME).contains(&check_out) {
        return Err(invalid("checkout must be between 10:00 AM and 12:00 PM"));
    }
    if !SUPPORTED_TIME_ZONES.contains(&schedule.time_zone.as_str()) {
        return Err(invalid("choose a US time zone"));
    }
    let details = &mut input.details;
    for (value, label, limit) in [
        (
            &mut details.entry_instructions,
            "entry instructions",
            MAX_INSTRUCTION_CHARS,
        ),
        (&mut details.entry_code, "entry code", MAX_ENTRY_CODE_CHARS),
        (&mut details.wifi_name, "Wi-Fi name", MAX_WIFI_CHARS),
        (&mut details.wifi_password, "Wi-Fi password", MAX_WIFI_CHARS),
        (
            &mut details.checkout_instructions,
            "checkout instructions",
            MAX_CHECKOUT_CHARS,
        ),
    ] {
        *value = value.trim().to_owned();
        if value.chars().count() > limit {
            return Err(invalid(format!(
                "{label} must be at most {limit} characters"
            )));
        }
    }
    if details.entry_instructions.is_empty() {
        return Err(invalid("tell your guest how to get in"));
    }
    let shown = [
        &details.entry_instructions,
        &details.entry_code,
        &details.wifi_name,
        &details.checkout_instructions,
    ];
    if shown.iter().any(|text| contact_info::found(text)) {
        return Err(invalid(contact_info::NOTICE));
    }
    Ok(input)
}

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use chrono_tz::Tz;
use uuid::Uuid;

use super::{Booking, Clock, ENABLED_VARIABLE, Error, Move, Stage, StayCompleter, Store};

const STATUS_CONFIRMED: &str = "confirmed";
const STATUS_COMPLETED: &str = "completed";
const DEFAULT_CHECK_OUT_TIME: &str = "11:00";
const CHECK_OUT_NOTICE: TimeDelta = TimeDelta::hours(2);
const TEST_KEY_PREFIXES: [&str; 2] = ["sk_test_", "rk_test_"];

pub fn enabled(lookup: impl Fn(&str) -> String, stripe_key: &str) -> Result<bool, Error> {
    if lookup(ENABLED_VARIABLE).trim() != "true" {
        return Ok(false);
    }
    if TEST_KEY_PREFIXES
        .iter()
        .any(|prefix| stripe_key.starts_with(prefix))
    {
        return Ok(true);
    }
    Err(Error::LiveKey)
}

pub struct TimeSkipService {
    store: Arc<dyn Store>,
    stays: Arc<dyn StayCompleter>,
    now: Clock,
}

impl TimeSkipService {
    pub fn new(store: Arc<dyn Store>, stays: Arc<dyn StayCompleter>) -> Self {
        Self {
            store,
            stays,
            now: Utc::now,
        }
    }

    pub async fn stages(&self, member_id: Uuid, booking_id: Uuid) -> Result<Vec<Stage>, Error> {
        let booking = self.store.booking(member_id, booking_id).await?;
        Ok(stages_for(&booking.status).to_vec())
    }

    pub async fn skip(&self, member_id: Uuid, booking_id: Uuid, stage: &str) -> Result<(), Error> {
        let booking = self.store.booking(member_id, booking_id).await?;
        let stage = stages_for(&booking.status)
            .iter()
            .copied()
            .find(|offered| offered.as_str() == stage)
            .ok_or(Error::StageUnavailable)?;
        let to = move_to(stage, &booking, (self.now)())?;
        self.store.move_booking(member_id, booking_id, &to).await?;
        tracing::info!(
            booking_id = %booking_id,
            stage = stage.as_str(),
            account_id = %member_id,
            "Test booking skipped ahead"
        );
        if let Err(error) = self.stays.complete_finished().await {
            tracing::error!(
                booking_id = %booking_id,
                %error,
                "Complete stays after a time skip"
            );
        }
        Ok(())
    }
}

fn stages_for(status: &str) -> &'static [Stage] {
    match status {
        STATUS_CONFIRMED => &[Stage::Arrival, Stage::Checkout, Stage::Reviews],
        STATUS_COMPLETED => &[Stage::Reviews],
        _ => &[],
    }
}

pub(super) fn move_to(stage: Stage, booking: &Booking, now: DateTime<Utc>) -> Result<Move, Error> {
    let zone: Tz = if booking.time_zone.is_empty() {
        Tz::UTC
    } else {
        booking
            .time_zone
            .parse()
            .map_err(|_| Error::UnknownTimeZone(booking.time_zone.clone()))?
    };
    let today = now.with_timezone(&zone).date_naive();
    let yesterday = today - TimeDelta::days(1);
    let nights = TimeDelta::days(i64::from(booking.nights));
    let mut check_out_time = DEFAULT_CHECK_OUT_TIME.to_owned();
    let (starts_on, ends_on) = match stage {
        Stage::Arrival => (
            yesterday,
            yesterday + TimeDelta::days(i64::from(booking.nights.max(2))),
        ),
        Stage::Checkout => {
            let closing = (now + CHECK_OUT_NOTICE).with_timezone(&zone);
            check_out_time = closing.format("%H:%M").to_string();
            let ends_on = closing.date_naive();
            (ends_on - nights, ends_on)
        }
        Stage::Reviews => (yesterday - nights, yesterday),
    };
    Ok(Move {
        starts_on,
        ends_on,
        check_out_time,
    })
}

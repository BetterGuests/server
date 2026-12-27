use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use betterguests::third_party_integrations::repull::{
    Client, Guest, NewPlace, NewReservation, Night, NightChange, Place, Reservation,
    ReservationStatus,
};
use chrono::{Days, NaiveDate, Utc};
use tokio::time::Instant;
use uuid::Uuid;

use crate::app::App;
use crate::limits::{
    MOST_CALLS, NIGHTS, PLACE_NAMES, is_playground, open_stays, places_to_use, refuse_connected,
};

const NIGHTLY_CENTS: i64 = 12_000;
const FIRST_NIGHT_COMPARED: u64 = 2;
const LAST_NIGHT_COMPARED: u64 = 360;
const EARLIEST_STAY: u64 = 60;
const LATEST_STAY: u64 = 330;
const LATEST_START_OF_THE_SEARCH: u64 = 180;
const LISTED_WITHIN: Duration = Duration::from_secs(20);
const SETTLES_WITHIN: Duration = Duration::from_secs(60);
const LOOK_EVERY: Duration = Duration::from_secs(4);
const REASON: &str = "Playground test finished";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stay {
    pub listing_id: Uuid,
    pub place_id: i64,
    pub check_in: NaiveDate,
    pub check_out: NaiveDate,
    pub total_cents: i64,
}

impl Stay {
    pub fn nights(&self) -> Vec<NaiveDate> {
        self.check_in
            .iter_days()
            .take_while(|night| *night < self.check_out)
            .collect()
    }
}

impl std::fmt::Display for Stay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} to {}", self.check_in, self.check_out)
    }
}

#[derive(Default)]
struct Trail {
    touched: bool,
    reservations: BTreeSet<i64>,
    stays: Vec<(Stay, String)>,
    closed: Vec<Stay>,
    prices: Vec<(i64, NaiveDate, i64)>,
}

pub struct Playground {
    client: Client,
    cleanup: Client,
    trail: Mutex<Trail>,
}

fn new_place(name: &str) -> NewPlace {
    NewPlace {
        name: name.to_owned(),
        street: "1 Playground Way".to_owned(),
        city: "Phoenix".to_owned(),
        state: "AZ".to_owned(),
        postal_code: "85001".to_owned(),
        country_code: "US".to_owned(),
        nightly_cents: NIGHTLY_CENTS,
    }
}

pub fn compared_nights() -> (NaiveDate, NaiveDate) {
    let today = Utc::now().date_naive();
    (
        today + Days::new(FIRST_NIGHT_COMPARED),
        today + Days::new(LAST_NIGHT_COMPARED),
    )
}

pub fn pick_stays(
    calendar: &[Night],
    listing_id: Uuid,
    place_id: i64,
    wanted: usize,
) -> anyhow::Result<Vec<Stay>> {
    let today = Utc::now().date_naive();
    let days_to_choose_from = u128::from(LATEST_START_OF_THE_SEARCH - EARLIEST_STAY);
    let shift = Uuid::new_v4().as_u128() % days_to_choose_from;
    let latest = today + Days::new(LATEST_STAY);
    let from = |days: u64| {
        open_stays(
            calendar,
            today + Days::new(EARLIEST_STAY + days)..=latest,
            wanted,
        )
    };
    let mut starts = from(u64::try_from(shift)?);
    if starts.len() < wanted {
        starts = from(0);
    }
    ensure!(
        starts.len() == wanted,
        "place {place_id} has only {} free test stays, {wanted} are needed",
        starts.len()
    );
    let price_of = |date: NaiveDate| {
        calendar
            .iter()
            .find(|night| night.date == date)
            .and_then(|night| night.price_cents)
            .context("a night has no price")
    };
    starts
        .into_iter()
        .map(|check_in| {
            let mut stay = Stay {
                listing_id,
                place_id,
                check_in,
                check_out: check_in + Days::new(NIGHTS),
                total_cents: 0,
            };
            for night in stay.nights() {
                stay.total_cents += price_of(night)?;
            }
            Ok(stay)
        })
        .collect()
}

impl Playground {
    pub fn new(client: Client, whole_run: Client) -> Self {
        Self {
            client,
            cleanup: whole_run.with_call_cap(MOST_CALLS),
            trail: Mutex::default(),
        }
    }

    fn trail(&self) -> MutexGuard<'_, Trail> {
        self.trail.lock().expect("the list of what this run did")
    }

    pub fn is_touched(&self) -> bool {
        self.trail().touched
    }

    pub fn calls_made(&self) -> u32 {
        self.cleanup.calls_made()
    }

    async fn refuse_if_connected(&self, place: &Place) -> anyhow::Result<()> {
        let has_system = self.client.is_connected(place.id).await?;
        refuse_connected(place, has_system).map_err(anyhow::Error::msg)
    }

    pub async fn open_places(&self) -> anyhow::Result<Vec<Place>> {
        let all = self.client.all_properties().await?;
        let known = places_to_use(&all).map_err(anyhow::Error::msg)?;
        for place in known.iter().flatten().filter(|place| place.active) {
            self.refuse_if_connected(place).await?;
        }
        self.trail().touched = true;
        let mut wanted = Vec::new();
        for (name, place) in PLACE_NAMES.iter().zip(known) {
            match place {
                Some(place) if place.active => wanted.push(place.id),
                Some(place) => {
                    self.client.activate_listing(place.id).await?;
                    self.refuse_if_connected(&place).await?;
                    wanted.push(place.id);
                }
                None => wanted.push(self.client.create_listing(&new_place(name)).await?),
            }
        }
        self.listed(&wanted).await
    }

    async fn listed(&self, wanted: &[i64]) -> anyhow::Result<Vec<Place>> {
        let give_up_at = Instant::now() + LISTED_WITHIN;
        loop {
            let active = self.client.active_properties().await?;
            let places: Vec<Place> = wanted
                .iter()
                .filter_map(|id| active.iter().find(|place| place.id == *id).cloned())
                .collect();
            if places.len() == wanted.len() {
                return Ok(places);
            }
            ensure!(
                Instant::now() < give_up_at,
                "Repull lists only {} of the {} places",
                places.len(),
                wanted.len()
            );
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    pub async fn calendar(&self, place_id: i64) -> anyhow::Result<Vec<Night>> {
        let (first, last) = compared_nights();
        Ok(self.client.availability(place_id, first, last).await?)
    }

    pub async fn nights_of(&self, stay: &Stay) -> anyhow::Result<Vec<Night>> {
        let last = stay.check_out - Days::new(1);
        let nights = self
            .client
            .availability(stay.place_id, stay.check_in, last)
            .await?;
        ensure!(
            nights.len() == stay.nights().len(),
            "Repull showed {} nights for {stay}",
            nights.len()
        );
        Ok(nights)
    }

    pub async fn nights_are(&self, stay: &Stay, open: bool) -> anyhow::Result<String> {
        let nights = self.nights_of(stay).await?;
        let word = if open { "open" } else { "closed" };
        ensure!(
            nights.iter().all(|night| night.available == open),
            "not every night from {stay} is {word}"
        );
        Ok(format!("{stay} {word}"))
    }

    pub async fn reservation(&self, id: i64) -> anyhow::Result<Reservation> {
        Ok(self.client.reservation(id).await?)
    }

    pub async fn live_on(&self, stay: &Stay) -> anyhow::Result<Vec<Reservation>> {
        live_on(&self.client, stay).await
    }

    pub async fn nothing_on(&self, stay: &Stay) -> anyhow::Result<String> {
        let live = self.live_on(stay).await?;
        ensure!(live.is_empty(), "Repull has {} on {stay}", named(&live));
        Ok(format!("no booking there on {stay}"))
    }

    pub fn expect(&self, stay: &Stay, email: &str) {
        self.trail().stays.push((*stay, email.to_owned()));
    }

    pub async fn book_directly(&self, stay: &Stay, guest: Guest, key: &str) -> anyhow::Result<i64> {
        self.expect(stay, &guest.email);
        let wanted = NewReservation {
            place_id: stay.place_id,
            connected: false,
            check_in: stay.check_in,
            check_out: stay.check_out,
            guest,
            our_code: "BG-PROOF".to_owned(),
            pays_here: false,
        };
        let made = self.client.create_reservation(&wanted, key).await?;
        self.trail().reservations.insert(made.id);
        Ok(made.id)
    }

    pub async fn close(&self, stay: &Stay) -> anyhow::Result<()> {
        self.trail().closed.push(*stay);
        let change = NightChange {
            available: Some(false),
            price_cents: None,
        };
        self.client
            .set_availability(stay.place_id, &stay.nights(), change)
            .await?;
        Ok(())
    }

    pub async fn change_prices(&self, stay: &Stay, new_price: i64) -> anyhow::Result<()> {
        for night in self.nights_of(stay).await? {
            let price = night.price_cents.context("a night has no price")?;
            self.trail().prices.push((stay.place_id, night.date, price));
        }
        let change = NightChange {
            available: None,
            price_cents: Some(new_price),
        };
        self.client
            .set_availability(stay.place_id, &stay.nights(), change)
            .await?;
        Ok(())
    }

    pub async fn clear_bookings(&self, app: &App) -> anyhow::Result<String> {
        let mut problems = Vec::new();
        if let Err(problem) = end_through_the_app(app).await {
            problems.push(format!("{problem:#}"));
        }
        let mut known = self.trail().reservations.clone();
        match app.every_reservation().await {
            Ok(saved) => known.extend(saved),
            Err(problem) => problems.push(format!("{problem:#}")),
        }
        let mut by_hand = 0;
        for id in &known {
            match self.cancel_if_live(*id).await {
                Ok(cancelled) => by_hand += usize::from(cancelled),
                Err(problem) => problems.push(format!("booking {id}: {problem:#}")),
            }
        }
        let stays = self.trail().stays.clone();
        for (stay, email) in &stays {
            match self.cancel_unsaved(stay, email).await {
                Ok(cancelled) => by_hand += cancelled,
                Err(problem) => problems.push(format!("{stay}: {problem:#}")),
            }
        }
        ensure!(problems.is_empty(), "{}", problems.join("; "));
        Ok(format!(
            "{} bookings checked, {by_hand} still live and cancelled directly",
            known.len()
        ))
    }

    async fn cancel_if_live(&self, id: i64) -> anyhow::Result<bool> {
        let there = self.cleanup.reservation(id).await?;
        if there.status == ReservationStatus::Cancelled {
            return Ok(false);
        }
        self.cleanup.cancel_reservation(id, REASON).await?;
        Ok(true)
    }

    async fn cancel_unsaved(&self, stay: &Stay, email: &str) -> anyhow::Result<usize> {
        let live = live_on(&self.cleanup, stay).await?;
        let (ours, others): (Vec<_>, Vec<_>) = live
            .into_iter()
            .partition(|reservation| has_email(reservation, email));
        for reservation in &ours {
            self.cleanup
                .cancel_reservation(reservation.id, REASON)
                .await?;
        }
        ensure!(
            others.is_empty(),
            "Repull has {} and this run cannot tell whose it is",
            named(&others)
        );
        Ok(ours.len())
    }

    async fn undo_calendar_changes(&self) -> anyhow::Result<()> {
        let (closed, prices) = {
            let trail = self.trail();
            (trail.closed.clone(), trail.prices.clone())
        };
        for stay in closed {
            let open = NightChange {
                available: Some(true),
                price_cents: None,
            };
            let kept_closed = self
                .cleanup
                .set_availability(stay.place_id, &stay.nights(), open)
                .await?;
            ensure!(kept_closed.is_empty(), "{stay} stayed closed at Repull");
        }
        for (place_id, night, price) in prices {
            let old_price = NightChange {
                available: None,
                price_cents: Some(price),
            };
            self.cleanup
                .set_availability(place_id, &[night], old_price)
                .await?;
        }
        Ok(())
    }

    pub async fn put_away(&self, keep: bool) -> anyhow::Result<String> {
        let undone = self.undo_calendar_changes().await;
        let away = if keep {
            self.kept().await
        } else {
            self.hide().await
        };
        undone.context("put the changed nights and prices back")?;
        away
    }

    async fn active_playground(&self) -> anyhow::Result<Vec<Place>> {
        let mut active = self.cleanup.active_properties().await?;
        active.retain(is_playground);
        Ok(active)
    }

    async fn kept(&self) -> anyhow::Result<String> {
        let kept: Vec<String> = self
            .active_playground()
            .await?
            .iter()
            .map(|place| format!("{} ({})", place.name, place.id))
            .collect();
        Ok(format!("kept active: {}", kept.join(", ")))
    }

    async fn hide(&self) -> anyhow::Result<String> {
        let active = self.active_playground().await?;
        for place in &active {
            self.cleanup.deactivate_listing(place.id).await?;
        }
        let left = self.active_playground().await?;
        if !left.is_empty() {
            bail!("{} playground places are still active", left.len());
        }
        Ok(format!(
            "{} places hidden, no playground place is active",
            active.len()
        ))
    }
}

pub fn has_email(reservation: &Reservation, email: &str) -> bool {
    reservation
        .guest
        .as_ref()
        .is_some_and(|guest| guest.email.eq_ignore_ascii_case(email))
}

pub fn named(reservations: &[Reservation]) -> String {
    let numbers: Vec<String> = reservations
        .iter()
        .map(|reservation| reservation.id.to_string())
        .collect();
    match numbers.as_slice() {
        [] => "no live booking".to_owned(),
        [one] => format!("live booking {one}"),
        many => format!("live bookings {}", many.join(", ")),
    }
}

async fn live_on(client: &Client, stay: &Stay) -> anyhow::Result<Vec<Reservation>> {
    let mut found = client
        .reservations_on(stay.place_id, stay.check_in, stay.check_out)
        .await?;
    found.retain(|reservation| reservation.status != ReservationStatus::Cancelled);
    Ok(found)
}

async fn end_through_the_app(app: &App) -> anyhow::Result<()> {
    let give_up_at = Instant::now() + SETTLES_WITHIN;
    loop {
        let ended = async {
            app.end_every_booking().await?;
            app.repull_job().await?;
            app.background_syncs_done().await
        }
        .await;
        let still_open = app.open_sends().await?;
        if still_open == 0 && ended.is_ok() {
            return Ok(());
        }
        if Instant::now() >= give_up_at {
            ended?;
            bail!("{still_open} bookings did not settle through the app");
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

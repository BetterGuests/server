#[path = "repull_proof/app.rs"]
mod app;
#[path = "sandbox/database.rs"]
mod database;
#[path = "../third_party_integrations/repull/fake_repull.rs"]
mod fake_repull;
#[path = "../stripe_api/fake_stripe.rs"]
mod fake_stripe;
#[path = "repull_proof/limits.rs"]
mod limits;
#[path = "repull_proof/playground.rs"]
mod playground;
#[path = "repull_proof/pretend.rs"]
mod pretend;
#[path = "repull_proof/report.rs"]
mod report;

use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use betterguests::bookings::Error;
use betterguests::logging;
use betterguests::third_party_integrations::repull::{Night, Reservation, ReservationStatus};
use sqlx::postgres::PgConnectOptions;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::Instant;
use uuid::Uuid;

use app::{App, Booked, RepullAccess, guest_of};
use database::throwaway_database;
use limits::{KEY_VARIABLE, MOST_CALLS, Options, live_key, options};
use playground::{Playground, Stay, compared_nights, has_email, named, pick_stays};
use report::{Check, Report};

const APP_DATABASE_VARIABLE: &str = "TEST_DATABASE_URL";
const ADMIN_DATABASE_VARIABLE: &str = "TEST_SUPERUSER_DATABASE_URL";
const REAL_REPULL: &str = "https://api.repull.dev";
const LOOK_EVERY: Duration = Duration::from_secs(4);
const CHANGES_WITHIN: Duration = Duration::from_secs(60);
const PRICE_RISE: i64 = 3_700;

struct Linked {
    listing_id: Uuid,
    place_id: i64,
    name: String,
    name_there: String,
}

struct Stays {
    approved: Stay,
    cancelled: Stay,
    twice: Stay,
    taken: Stay,
    outside: Stay,
    repriced: Stay,
    declined: Stay,
}

struct Proof {
    app: App,
    repull: Playground,
    report: Report,
}

fn dollars(cents: i64) -> String {
    format!("${}.{:02}", cents / 100, cents % 100)
}

fn note(text: &str) {
    println!("NOTE  {text}");
}

impl Proof {
    fn keep<T>(&mut self, check: Check, outcome: anyhow::Result<(T, String)>) -> Option<T> {
        let (kept, outcome) = match outcome {
            Ok((kept, detail)) => (Some(kept), Ok(detail)),
            Err(problem) => (None, Err(problem)),
        };
        self.report.record(check, outcome);
        kept
    }

    async fn run(&mut self) -> anyhow::Result<()> {
        let ready = self.open_places().await;
        let Some(places) = self.keep(Check::PlacesReady, ready) else {
            return Ok(());
        };
        let stays = self.prove_places(&places).await?;
        let booked = self.prove_booked(&stays.approved).await;
        let (stay, booked) = match booked {
            Some(booked) => (stays.approved, Ok(booked)),
            None => (
                stays.cancelled,
                self.request_and_approve(&stays.cancelled).await,
            ),
        };
        self.prove_cancelled(&stay, booked).await;
        self.prove_taken(&stays.taken).await;
        self.prove_outside(&stays.outside).await;
        let repriced = self.follow_the_price(&stays.repriced).await;
        self.report.record(Check::PriceFollows, repriced);
        self.prove_twice(&stays.twice).await;
        self.prove_declined(&stays.declined).await;
        Ok(())
    }

    async fn open_places(&self) -> anyhow::Result<(Vec<Linked>, String)> {
        let mut linked = Vec::new();
        for place in self.repull.open_places().await? {
            let (listing_id, there) = self.app.add_place(place.id, &place.name).await?;
            linked.push(Linked {
                listing_id,
                place_id: place.id,
                name: self.app.title(listing_id).await?,
                name_there: there.name,
            });
        }
        let numbers: Vec<String> = linked
            .iter()
            .map(|place| place.place_id.to_string())
            .collect();
        let detail = format!("places {}", numbers.join(", "));
        Ok((linked, detail))
    }

    async fn prove_places(&mut self, places: &[Linked]) -> anyhow::Result<Stays> {
        let [first, second, third] = places else {
            bail!("{} places are ready, expected 3", places.len());
        };
        self.report
            .record(Check::NamesMatch, names_match([first, second, third]));
        let mut calendars = Vec::new();
        for place in places {
            calendars.push((place, self.repull.calendar(place.place_id).await?));
        }
        let prices = self.prices_match(&calendars).await;
        self.report.record(Check::PricesMatch, prices);
        let nights = self.nights_match(&calendars).await;
        self.report.record(Check::NightsMatch, nights);

        let mut picked = Vec::new();
        for ((place, calendar), wanted) in calendars.iter().zip([3, 2, 2]) {
            picked.extend(pick_stays(
                calendar,
                place.listing_id,
                place.place_id,
                wanted,
            )?);
        }
        let [
            approved,
            cancelled,
            twice,
            taken,
            outside,
            repriced,
            declined,
        ] = picked[..]
        else {
            bail!("{} test stays were found, expected 7", picked.len());
        };
        Ok(Stays {
            approved,
            cancelled,
            twice,
            taken,
            outside,
            repriced,
            declined,
        })
    }

    async fn prices_match(&self, calendars: &[(&Linked, Vec<Night>)]) -> anyhow::Result<String> {
        let (first, last) = compared_nights();
        let mut compared = 0;
        for (place, calendar) in calendars {
            let ours = self.app.prices(place.listing_id, first, last).await?;
            for night in calendar {
                let (Some(there), Some(here)) = (night.price_cents, ours.get(&night.date)) else {
                    continue;
                };
                ensure!(
                    there == *here,
                    "{} on {}: {} at Repull, {} here",
                    place.name,
                    night.date,
                    dollars(there),
                    dollars(*here)
                );
                compared += 1;
            }
        }
        ensure!(compared > 0, "Repull showed no prices");
        Ok(format!("{compared} nights have the same price"))
    }

    async fn nights_match(&self, calendars: &[(&Linked, Vec<Night>)]) -> anyhow::Result<String> {
        let (first, last) = compared_nights();
        let (mut open, mut closed) = (0, 0);
        for (place, calendar) in calendars {
            let ours = self.app.closed_here(place.listing_id).await?;
            for date in first.iter_days().take_while(|date| *date < last) {
                let open_there = calendar.iter().any(|night| {
                    night.date == date && night.available && night.price_cents.is_some()
                });
                let open_here = !ours.iter().any(|(from, to)| *from <= date && date < *to);
                ensure!(
                    open_there == open_here,
                    "{} on {date}: open at Repull is {open_there}, open here is {open_here}",
                    place.name
                );
                if open_here {
                    open += 1;
                } else {
                    closed += 1;
                }
            }
        }
        ensure!(open > 0, "no night is open");
        Ok(format!("{open} open and {closed} closed on both sides"))
    }

    async fn request(&self, stay: &Stay) -> anyhow::Result<Booked> {
        let guest_id = self.app.new_guest().await?;
        self.repull.expect(stay, &guest_of(guest_id).email);
        self.app.request(guest_id, stay).await
    }

    async fn request_and_approve(&self, stay: &Stay) -> anyhow::Result<Booked> {
        let booked = self.request(stay).await?;
        self.app
            .approve(booked.booking_id)
            .await
            .context("the host could not approve")?;
        Ok(booked)
    }

    async fn sent_as(&self, booked: Booked) -> anyhow::Result<i64> {
        let send = self
            .app
            .send_of(booked.booking_id)
            .await?
            .context("our database has no Repull booking")?;
        ensure!(
            send.state == "sent",
            "our database says the Repull booking is {}",
            send.state
        );
        send.reservation_id
            .context("our database has no Repull booking number")
    }

    async fn prove_booked(&mut self, stay: &Stay) -> Option<Booked> {
        let approved = match self.request_and_approve(stay).await {
            Ok(booked) => self
                .booked_there(stay, booked)
                .await
                .map(|(id, detail)| ((booked, id), detail)),
            Err(problem) => Err(problem),
        };
        let (booked, reservation_id) = self.keep(Check::BookedThere, approved)?;
        let found = self.found_with_email(stay, booked, reservation_id).await;
        self.report.record(Check::FoundByLookup, found);
        let closed = self.nights_become(stay, false).await;
        self.report.record(Check::NightsClosedThere, closed);
        let charged = self.charged_once(booked);
        self.report.record(Check::ChargedOnce, charged);
        let again = self.approve_again(booked).await;
        self.report.record(Check::ApprovedTwice, again);
        Some(booked)
    }

    async fn booked_there(&self, stay: &Stay, booked: Booked) -> anyhow::Result<(i64, String)> {
        self.app
            .ended_as(booked.booking_id, "confirmed", "paid")
            .await?;
        let id = self.sent_as(booked).await?;
        let there = self.repull.reservation(id).await?;
        ensure!(
            there.status == ReservationStatus::Confirmed
                && (there.place_id, there.check_in, there.check_out)
                    == (stay.place_id, stay.check_in, stay.check_out),
            "Repull has booking {id} as {:?}, place {}, {} to {}",
            there.status,
            there.place_id,
            there.check_in,
            there.check_out
        );
        note(&format!(
            "Repull stored {} as the total of booking {id}, ours is {}",
            there.total_cents.map_or("nothing".to_owned(), dollars),
            dollars(stay.total_cents)
        ));
        Ok((id, format!("booking {id}, {stay}")))
    }

    async fn only_row(&self, stay: &Stay, reservation_id: i64) -> anyhow::Result<Reservation> {
        let live = self.repull.live_on(stay).await?;
        let [only] = live.as_slice() else {
            bail!("Repull lists {} on {stay}", named(&live));
        };
        ensure!(
            only.id == reservation_id,
            "Repull lists booking {}, ours is {reservation_id}",
            only.id
        );
        Ok(only.clone())
    }

    async fn found_with_email(
        &self,
        stay: &Stay,
        booked: Booked,
        reservation_id: i64,
    ) -> anyhow::Result<String> {
        let only = self.only_row(stay, reservation_id).await?;
        ensure!(
            has_email(&only, &guest_of(booked.guest_id).email),
            "Repull lists booking {} without our guest's email",
            only.id
        );
        Ok(format!("one row, booking {reservation_id}"))
    }

    async fn nights_become(&self, stay: &Stay, open: bool) -> anyhow::Result<String> {
        let give_up_at = Instant::now() + CHANGES_WITHIN;
        loop {
            let nights = self.repull.nights_are(stay, open).await;
            if nights.is_ok() || Instant::now() >= give_up_at {
                return nights;
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    fn charged_once(&self, booked: Booked) -> anyhow::Result<String> {
        let (status, charges) = self.app.stripe().payment(booked.booking_id)?;
        ensure!(
            status == "succeeded" && charges == 1,
            "the payment is {status} with {charges} charges"
        );
        Ok("1 charge at the pretend Stripe".to_owned())
    }

    async fn approve_again(&self, booked: Booked) -> anyhow::Result<String> {
        let calls = || (self.repull.calls_made(), self.app.stripe().calls());
        let before = calls();
        match self.app.approve(booked.booking_id).await {
            Err(Error::NotAwaitingApproval) => {}
            Err(problem) => bail!("approving again answered: {problem}"),
            Ok(()) => bail!("approving again was accepted"),
        }
        self.app.repull_job().await?;
        ensure!(calls() == before, "approving again called Repull or Stripe");
        Ok("refused, no call to Repull or Stripe".to_owned())
    }

    async fn prove_cancelled(&mut self, stay: &Stay, booked: anyhow::Result<Booked>) {
        let started = Instant::now();
        let cancelled = match booked {
            Ok(booked) => self.cancel(booked).await,
            Err(problem) => Err(problem.context("no approved stay to cancel")),
        };
        if !self.report.record(Check::CancelledBothSides, cancelled) {
            return;
        }
        let there = self.nights_become(stay, true).await;
        if there.is_ok() {
            note(&format!(
                "Repull showed the nights open {:.1} seconds after the cancel started",
                started.elapsed().as_secs_f64()
            ));
        }
        self.report.record(Check::OpenThere, there);
        let here = self.opens_here(stay).await;
        self.report.record(Check::OpenHere, here);
    }

    async fn cancel(&self, booked: Booked) -> anyhow::Result<String> {
        let id = self.sent_as(booked).await?;
        self.app.cancel(booked).await?;
        let give_up_at = Instant::now() + CHANGES_WITHIN;
        loop {
            let send = self.app.send_of(booked.booking_id).await?;
            let state = send.map_or("missing".to_owned(), |send| send.state);
            if state == "cancelled" {
                break;
            }
            ensure!(
                Instant::now() < give_up_at,
                "our database still says the Repull booking is {state}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let ended = self.app.ending(booked.booking_id).await?;
        ensure!(
            ended.booking == "cancelled" && ended.cancelled_by.as_deref() == Some("guest"),
            "our booking is {} by {:?}",
            ended.booking,
            ended.cancelled_by
        );
        let there = self.repull.reservation(id).await?;
        ensure!(
            there.status == ReservationStatus::Cancelled,
            "booking {id} is {:?} at Repull",
            there.status
        );
        Ok(format!("booking {id}"))
    }

    async fn opens_here(&self, stay: &Stay) -> anyhow::Result<String> {
        self.app.background_syncs_done().await?;
        let first_sync_was_enough = self.app.is_open_here(stay).await?;
        if !first_sync_was_enough {
            self.app.sync(stay.listing_id).await?;
        }
        note(if first_sync_was_enough {
            "Our own sync right after the cancel already saw the nights open"
        } else {
            "Our own sync right after the cancel was too early, so the nights needed one more sync"
        });
        ensure!(
            self.app.is_open_here(stay).await?,
            "{stay} is still closed here"
        );
        Ok(format!("{stay} open"))
    }

    async fn prove_taken(&mut self, stay: &Stay) {
        let ended = match self.request(stay).await {
            Ok(booked) => self
                .nights_go_before_approval(stay, booked)
                .await
                .map(|detail| (booked, detail)),
            Err(problem) => Err(problem),
        };
        let Some(booked) = self.keep(Check::TakenEnded, ended) else {
            return;
        };
        let free = self.not_charged(booked);
        self.report.record(Check::TakenNotCharged, free);
        let told = self.guest_told(booked).await;
        self.report.record(Check::TakenGuestTold, told);
        let nothing = self.repull.nothing_on(stay).await;
        self.report.record(Check::TakenNothingSent, nothing);
    }

    async fn nights_go_before_approval(
        &self,
        stay: &Stay,
        booked: Booked,
    ) -> anyhow::Result<String> {
        self.repull.close(stay).await?;
        match self.app.approve(booked.booking_id).await {
            Err(Error::DatesTaken) => {}
            Err(problem) => bail!("the host was told: {problem}"),
            Ok(()) => bail!("the host was told the booking is on"),
        }
        let ended = self
            .app
            .ended_as(booked.booking_id, "cancelled", "released")
            .await?;
        ensure!(
            ended.cancelled_by.as_deref() == Some("dates_taken"),
            "the request ended as {:?}",
            ended.cancelled_by
        );
        Ok(format!("{stay} was closed at Repull first"))
    }

    fn not_charged(&self, booked: Booked) -> anyhow::Result<String> {
        let (status, charges) = self.app.stripe().payment(booked.booking_id)?;
        ensure!(
            status == "canceled" && charges == 0,
            "the payment is {status} with {charges} charges"
        );
        Ok("hold cancelled, 0 charges".to_owned())
    }

    async fn guest_told(&self, booked: Booked) -> anyhow::Result<String> {
        self.app.trip_updates_job().await?;
        self.app
            .notice(booked.guest_id, booked.booking_id)
            .await?
            .context("the guest has no notice")
    }

    async fn prove_outside(&mut self, stay: &Stay) {
        let closed = self.book_elsewhere(stay).await;
        if !self.report.record(Check::OutsideClosedHere, closed) {
            return;
        }
        let refused = self.guest_is_refused(stay).await;
        self.report.record(Check::OutsideRefused, refused);
    }

    async fn book_elsewhere(&self, stay: &Stay) -> anyhow::Result<String> {
        let somebody_else = Uuid::new_v4();
        let id = self
            .repull
            .book_directly(stay, guest_of(somebody_else), &somebody_else.to_string())
            .await?;
        self.app.sync(stay.listing_id).await?;
        ensure!(
            !self.app.is_open_here(stay).await?,
            "{stay} is still open here after booking {id}"
        );
        Ok(format!("booking {id}, {stay}"))
    }

    async fn guest_is_refused(&self, stay: &Stay) -> anyhow::Result<String> {
        let guest_id = self.app.new_guest().await?;
        match self.app.book(guest_id, stay).await {
            Err(Error::BookingOverlaps) => Ok("the dates are not available".to_owned()),
            Err(problem) => bail!("the guest was told: {problem}"),
            Ok(_) => bail!("the guest could request {stay}"),
        }
    }

    async fn follow_the_price(&self, stay: &Stay) -> anyhow::Result<String> {
        let new_price = stay.total_cents / stay.nights().len() as i64 + PRICE_RISE;
        self.repull.change_prices(stay, new_price).await?;
        self.app.sync(stay.listing_id).await?;
        let ours = self
            .app
            .prices(stay.listing_id, stay.check_in, stay.check_out)
            .await?;
        for night in self.repull.nights_of(stay).await? {
            let here = ours.get(&night.date).copied();
            ensure!(
                night.price_cents == Some(new_price) && here == Some(new_price),
                "{}: {:?} at Repull and {here:?} here, expected {new_price} cents",
                night.date,
                night.price_cents
            );
        }
        Ok(format!("{} a night, {stay}", dollars(new_price)))
    }

    async fn prove_twice(&mut self, stay: &Stay) {
        let approved = match self.request(stay).await {
            Ok(booked) => self.approve_twice_at_once(stay, booked).await,
            Err(problem) => Err(problem),
        };
        let Some((booked, reservation_id)) = self.keep(Check::TwiceOneBooking, approved) else {
            return;
        };
        let charged = self.charged_once(booked);
        self.report.record(Check::TwiceOneCharge, charged);
        let same = self.send_again(stay, booked, reservation_id).await;
        self.report.record(Check::SameKeySameBooking, same);
    }

    async fn approve_twice_at_once(
        &self,
        stay: &Stay,
        booked: Booked,
    ) -> anyhow::Result<((Booked, i64), String)> {
        let (one, two) = tokio::join!(
            self.app.approve(booked.booking_id),
            self.app.approve(booked.booking_id)
        );
        ensure!(
            one.is_ok() != two.is_ok(),
            "exactly one approval should work: {one:?}, {two:?}"
        );
        self.app
            .ended_as(booked.booking_id, "confirmed", "paid")
            .await?;
        let id = self.sent_as(booked).await?;
        self.only_row(stay, id).await?;
        Ok(((booked, id), format!("one row, booking {id}")))
    }

    async fn send_again(
        &self,
        stay: &Stay,
        booked: Booked,
        reservation_id: i64,
    ) -> anyhow::Result<String> {
        let send = self
            .app
            .send_of(booked.booking_id)
            .await?
            .context("our database has no Repull booking")?;
        let again = self
            .repull
            .book_directly(stay, guest_of(booked.guest_id), &send.send_key)
            .await?;
        ensure!(
            again == reservation_id,
            "the same key made booking {again} beside {reservation_id}"
        );
        self.only_row(stay, reservation_id).await?;
        Ok(format!("one row, booking {reservation_id}"))
    }

    async fn prove_declined(&mut self, stay: &Stay) {
        let nothing = match self.request(stay).await {
            Ok(booked) => self.decline(stay, booked).await,
            Err(problem) => Err(problem),
        };
        if !self.report.record(Check::DeclinedNothingSent, nothing) {
            return;
        }
        let open = self.open_on_both_sides(stay).await;
        self.report.record(Check::DeclinedStaysOpen, open);
    }

    async fn decline(&self, stay: &Stay, booked: Booked) -> anyhow::Result<String> {
        let calls = self.repull.calls_made();
        self.app.decline(booked.booking_id).await?;
        self.app
            .ended_as(booked.booking_id, "declined", "released")
            .await?;
        self.app.repull_job().await?;
        ensure!(
            self.repull.calls_made() == calls,
            "the decline called Repull"
        );
        ensure!(
            self.app.send_of(booked.booking_id).await?.is_none(),
            "our database has a Repull booking"
        );
        self.repull.nothing_on(stay).await
    }

    async fn open_on_both_sides(&self, stay: &Stay) -> anyhow::Result<String> {
        ensure!(self.app.is_open_here(stay).await?, "{stay} is closed here");
        self.repull.nights_are(stay, true).await
    }
}

fn names_match(places: [&Linked; 3]) -> anyhow::Result<String> {
    for place in places {
        ensure!(
            place.name == place.name_there,
            "{:?} here, {:?} at Repull",
            place.name,
            place.name_there
        );
    }
    Ok(places.map(|place| place.name.as_str()).join(", "))
}

async fn prove(chosen: Options, access: &RepullAccess, databases: [PgConnectOptions; 2]) -> bool {
    let mut report = Report::default();
    let (app, client) = match App::start(databases, access).await {
        Ok(started) => started,
        Err(problem) => {
            report.record(Check::PlacesReady, Err(problem));
            return report.finish();
        }
    };
    let repull = Playground::new(app.stories_client(), client);
    let mut proof = Proof {
        app,
        repull,
        report,
    };
    let stopped = tokio::select! {
        outcome = proof.run() => outcome.err().map(|problem| format!("{problem:#}")),
        _ = told_to_stop() => Some("interrupted".to_owned()),
    };
    if let Some(reason) = stopped {
        println!("Stopped early: {reason}");
    }
    if proof.repull.is_touched() {
        let cleared = proof.repull.clear_bookings(&proof.app).await;
        proof.report.record(Check::NothingLeft, cleared);
        let away = proof.repull.put_away(chosen.keep).await;
        proof.report.record(Check::PlacesPutAway, away);
    } else {
        println!("Nothing was changed at Repull");
    }
    let passed = proof.report.finish();
    println!(
        "{} calls to {}, the most allowed is {MOST_CALLS}",
        proof.repull.calls_made(),
        if chosen.pretend {
            "the pretend Repull"
        } else {
            "Repull"
        }
    );
    passed
}

async fn told_to_stop() {
    let mut ended = signal(SignalKind::terminate()).expect("listen for a request to stop");
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = ended.recv() => {}
    }
}

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[tokio::main]
async fn main() -> ExitCode {
    logging::configure(None);
    let allowed = (|| {
        let chosen = options(std::env::args().skip(1))?;
        let key = if chosen.pretend {
            fake_repull::KEY.to_owned()
        } else {
            live_key(setting(KEY_VARIABLE), fake_repull::KEY)?
        };
        let app = throwaway_database(APP_DATABASE_VARIABLE, setting(APP_DATABASE_VARIABLE))?;
        let admin = throwaway_database(ADMIN_DATABASE_VARIABLE, setting(ADMIN_DATABASE_VARIABLE))?;
        Ok::<_, String>((chosen, key, [app, admin]))
    })();
    let (chosen, key, databases) = match allowed {
        Ok(allowed) => allowed,
        Err(reason) => {
            eprintln!("{reason}");
            return ExitCode::from(2);
        }
    };
    let pretend_repull = if chosen.pretend {
        Some(pretend::start_repull().await)
    } else {
        None
    };
    let address = match &pretend_repull {
        Some(fake) => fake.url.clone(),
        None => REAL_REPULL.to_owned(),
    };
    if prove(chosen, &RepullAccess { key, address }, databases).await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

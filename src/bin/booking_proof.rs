mod sandbox;

#[path = "booking_proof/app.rs"]
mod app;
#[path = "sandbox/database.rs"]
mod database;
#[path = "booking_proof/limits.rs"]
mod limits;
#[path = "booking_proof/payouts.rs"]
mod payouts;
#[path = "booking_proof/report.rs"]
mod report;
#[path = "booking_proof/stripe_side.rs"]
mod stripe_side;

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, bail, ensure};
use betterguests::bookings::Error;
use betterguests::stripe_api::Client;
use betterguests::{bookings::Booking, logging};
use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
use serde_json::Value;
use sqlx::postgres::PgConnectOptions;
use tokio::time::Instant;

use app::App;
use database::throwaway_database;
use limits::{KEY_VARIABLE, Options, options, sandbox_key};
use report::{Check, Report};
use sandbox::dollars;
use stripe_side::{Balance, Charged, Closed, StripeSide};

const APP_DATABASE_VARIABLE: &str = "TEST_DATABASE_URL";
const ADMIN_DATABASE_VARIABLE: &str = "TEST_SUPERUSER_DATABASE_URL";

pub const TOTAL: i64 = 100_000;
pub const FEE: i64 = 10_000;
const HOST_SHARE: i64 = 90_000;

const LOOK_EVERY: Duration = Duration::from_secs(5);
const SETTLES_WITHIN: Duration = Duration::from_secs(60);
const HOLD_BEFORE_CHARGE: TimeDelta = TimeDelta::seconds(60);
const CLOCK_DIFFERENCE: TimeDelta = TimeDelta::seconds(5);
const NOTICE_KIND: &str = "booking_cancelled";
const USUAL_CARD: &str = "4242 4242 4242 4242";
const CARD_CLEARED_AT_ONCE: &str = "4000 0000 0000 0077";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scenario {
    Approved,
    Declined,
    Unanswered,
    LostHold,
    Unpaid,
    RefusedByBank,
    LastMinute,
}

impl Scenario {
    const PAID: [Self; 6] = [
        Self::Approved,
        Self::Declined,
        Self::Unanswered,
        Self::LostHold,
        Self::RefusedByBank,
        Self::LastMinute,
    ];

    fn card(self) -> &'static str {
        match self {
            Self::Approved | Self::RefusedByBank => CARD_CLEARED_AT_ONCE,
            Self::Declined
            | Self::Unanswered
            | Self::LostHold
            | Self::Unpaid
            | Self::LastMinute => USUAL_CARD,
        }
    }

    fn letter(self) -> &'static str {
        match self {
            Self::Approved => "A",
            Self::Declined => "B",
            Self::Unanswered => "C",
            Self::Unpaid => "D",
            Self::LostHold => "E",
            Self::RefusedByBank => "F",
            Self::LastMinute => "G",
        }
    }

    fn days_ahead(self) -> u64 {
        match self {
            Self::Approved => 20,
            Self::Declined => 30,
            Self::Unanswered => 40,
            Self::Unpaid => 50,
            Self::LostHold => 60,
            Self::RefusedByBank => 70,
            Self::LastMinute => 1,
        }
    }

    fn page_check(self) -> Check {
        match self {
            Self::Approved => Check::ApprovedPage,
            Self::Declined => Check::DeclinedPage,
            Self::Unanswered => Check::UnansweredPage,
            Self::Unpaid => Check::UnpaidPage,
            Self::LostHold => Check::LostHoldPage,
            Self::RefusedByBank => Check::RefusedByBankPage,
            Self::LastMinute => Check::LastMinutePage,
        }
    }

    fn held_check(self) -> Option<Check> {
        match self {
            Self::Approved => Some(Check::ApprovedHeld),
            Self::Declined => Some(Check::DeclinedHeld),
            Self::Unanswered => Some(Check::UnansweredHeld),
            Self::LostHold => Some(Check::LostHoldHeld),
            Self::RefusedByBank => Some(Check::RefusedByBankHeld),
            Self::LastMinute => Some(Check::LastMinuteHeld),
            Self::Unpaid => None,
        }
    }
}

struct Opened {
    scenario: Scenario,
    booking: Booking,
    session_id: String,
}

struct Proof {
    app: App,
    stripe: StripeSide,
    report: Report,
}

fn shown(moment: DateTime<Utc>) -> String {
    moment.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn saved_text(row: &Value, field: &str) -> anyhow::Result<String> {
    row[field]
        .as_str()
        .map(str::to_owned)
        .with_context(|| format!("our database has no {field}"))
}

fn saved_time(row: &Value, field: &str) -> anyhow::Result<DateTime<Utc>> {
    let saved = saved_text(row, field)?;
    Ok(DateTime::parse_from_rfc3339(&saved)
        .with_context(|| format!("{field} is not a time"))?
        .to_utc())
}

fn ended_as(row: &Value, booking: &str, payment: &str) -> anyhow::Result<()> {
    ensure!(
        row["booking_status"] == booking && row["status"] == payment,
        "our database says booking {} and payment {}, expected {booking} and {payment}",
        row["booking_status"],
        row["status"]
    );
    Ok(())
}

fn write_links(path: &Path, opened: &[Opened]) -> anyhow::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .context("open the links file")?;
    for page in opened {
        writeln!(
            file,
            "{} {}",
            page.scenario.letter(),
            page.booking.checkout_url
        )?;
    }
    Ok(())
}

impl Proof {
    async fn run(&mut self, options: &Options) -> anyhow::Result<()> {
        if let Some(unpaid) = self.open(Scenario::Unpaid).await {
            self.prove_unpaid(&unpaid).await;
        }

        let mut opened = Vec::new();
        for scenario in Scenario::PAID {
            opened.extend(self.open(scenario).await);
        }
        write_links(&options.links, &opened)?;
        for page in &opened {
            println!(
                "Page {} needs card {}",
                page.scenario.letter(),
                page.scenario.card()
            );
        }
        println!(
            "Waiting up to {} minutes for {} test payments. The page addresses are in {}",
            options.wait.as_secs() / 60,
            opened.len(),
            options.links.display()
        );
        self.wait_for_payments(&opened, options.wait).await?;

        for page in &opened {
            let held = self.check_held(page).await;
            let Some(check) = page.scenario.held_check() else {
                continue;
            };
            if !self.report.record(check, held) {
                continue;
            }
            match page.scenario {
                Scenario::Approved => {
                    self.prove_approved(page).await;
                    self.prove_paid_out(page).await;
                }
                Scenario::Declined => self.prove_declined(page).await,
                Scenario::Unanswered => self.prove_unanswered(page).await,
                Scenario::LostHold => self.prove_lost_hold(page).await,
                Scenario::RefusedByBank => self.prove_refused_by_bank(page).await,
                Scenario::LastMinute => self.prove_last_minute(page).await,
                Scenario::Unpaid => {}
            }
        }
        Ok(())
    }

    async fn open(&mut self, scenario: Scenario) -> Option<Opened> {
        let opened = self.try_open(scenario).await;
        let (page, outcome) = match opened {
            Ok((page, detail)) => (Some(page), Ok(detail)),
            Err(problem) => (None, Err(problem)),
        };
        self.report.record(scenario.page_check(), outcome);
        page
    }

    async fn try_open(&self, scenario: Scenario) -> anyhow::Result<(Opened, String)> {
        let booking = self.app.book(scenario.days_ahead()).await?;
        let row = self.app.row(booking.id).await?;
        ended_as(&row, "awaiting_payment", "awaiting_card")?;
        let session_id = saved_text(&row, "checkout_session_id")?;
        let detail = self
            .stripe
            .open_page(&session_id, &booking.checkout_url)
            .await?;
        let detail = format!("{detail}, booking {}", booking.id);
        let page = Opened {
            scenario,
            booking,
            session_id,
        };
        Ok((page, detail))
    }

    async fn wait_for_payments(&self, opened: &[Opened], limit: Duration) -> anyhow::Result<()> {
        let give_up_at = Instant::now() + limit;
        let mut waiting: Vec<&Opened> = opened.iter().collect();
        loop {
            self.app.payment_job().await?;
            let mut still_waiting = Vec::new();
            for page in waiting {
                let row = self.app.row(page.booking.id).await?;
                if row["status"] == "awaiting_card" {
                    still_waiting.push(page);
                } else {
                    println!("{} is paid", page.scenario.letter());
                }
            }
            waiting = still_waiting;
            if waiting.is_empty() || Instant::now() >= give_up_at {
                return Ok(());
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    async fn check_held(&self, page: &Opened) -> anyhow::Result<String> {
        let row = self.app.row(page.booking.id).await?;
        ensure!(row["status"] != "awaiting_card", "nobody paid in time");
        ended_as(&row, "requested", "held")?;
        self.stripe.held(&page.session_id).await
    }

    async fn settled(&self, page: &Opened, booking: &str, payment: &str) -> anyhow::Result<Value> {
        let give_up_at = Instant::now() + SETTLES_WITHIN;
        loop {
            self.app.payment_job().await?;
            let row = self.app.row(page.booking.id).await?;
            let settled = ended_as(&row, booking, payment);
            if settled.is_ok() || Instant::now() >= give_up_at {
                return settled.map(|()| row);
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    async fn prove_unpaid(&mut self, page: &Opened) {
        let ended = self.leave_unpaid(page).await;
        self.report.record(Check::UnpaidEnded, ended);
        let closed = self.stripe.page_closed_unpaid(&page.session_id).await;
        self.report.record(Check::UnpaidClosed, closed);
        let open = self.dates_open_again(page).await;
        self.report.record(Check::UnpaidDatesOpen, open);
    }

    async fn leave_unpaid(&self, page: &Opened) -> anyhow::Result<String> {
        ensure!(
            self.app.dates_taken(page.booking.starts_on).await?,
            "the dates were not held while the guest was paying"
        );
        self.app.run_out_of_paying_time(page.booking.id).await?;
        self.settled(page, "cancelled", "released").await?;
        Ok(format!("booking {} cancelled", page.booking.id))
    }

    async fn dates_open_again(&self, page: &Opened) -> anyhow::Result<String> {
        let starts_on = page.booking.starts_on;
        ensure!(
            !self.app.dates_taken(starts_on).await?,
            "{starts_on} is still taken"
        );
        Ok(format!("{starts_on} to {}", page.booking.ends_on))
    }

    async fn prove_approved(&mut self, page: &Opened) {
        let charged = self.approve_and_charge(page).await;
        let (evidence, outcome) = match charged {
            Ok((charged, from, to)) => {
                let detail = format!(
                    "{} {} for {}, approved {}",
                    charged.intent,
                    charged.charge,
                    dollars(TOTAL),
                    shown(from)
                );
                (Some((charged, from, to)), Ok(detail))
            }
            Err(problem) => (None, Err(problem)),
        };
        self.report.record(Check::ChargedOnce, outcome);
        let Some((charged, from, to)) = evidence else {
            return;
        };

        let balance = self.host_balance().await;
        let before = balance.as_ref().ok().copied();
        let shown_balance = balance.map(|balance| {
            format!(
                "{} pending and {} available",
                dollars(balance.pending),
                dollars(balance.available)
            )
        });
        self.report.record(Check::HostBalance, shown_balance);
        self.report.record(Check::OurFee, our_fee(&charged));
        let row = self.app.row(page.booking.id).await;
        let row = match row {
            Ok(row) => row,
            Err(problem) => {
                self.report.record(Check::ReferencesSaved, Err(problem));
                return;
            }
        };
        self.report
            .record(Check::ReferencesSaved, references_saved(&row, &charged));
        self.report
            .record(Check::ChargeTime, charge_time(&row, &charged, from, to));
        let again = self.nothing_twice(page, &row, &charged, before).await;
        self.report.record(Check::NothingTwice, again);
    }

    async fn approve_and_charge(
        &self,
        page: &Opened,
    ) -> anyhow::Result<(Charged, DateTime<Utc>, DateTime<Utc>)> {
        let held_at = self.stripe.held_at(&page.session_id).await?;
        let since_the_hold = Utc::now() - held_at;
        if let Ok(rest) = (HOLD_BEFORE_CHARGE - since_the_hold).to_std() {
            tokio::time::sleep(rest).await;
        }
        let from = Utc::now();
        self.app.approve(page.booking.id).await?;
        let to = Utc::now();
        let give_up_at = Instant::now() + SETTLES_WITHIN;
        loop {
            let row = self.settled(page, "confirmed", "paid").await?;
            let complete = row["transfer_id"].is_string() && row["charged_at"].is_string();
            if complete || Instant::now() >= give_up_at {
                break;
            }
            tokio::time::sleep(LOOK_EVERY).await;
        }
        let charged = self.stripe.charged_once(&page.session_id).await?;
        Ok((charged, from, to))
    }

    async fn host_balance(&self) -> anyhow::Result<Balance> {
        let give_up_at = Instant::now() + SETTLES_WITHIN;
        loop {
            let balance = self.stripe.host_balance().await?;
            let total = balance.pending + balance.available;
            if total == HOST_SHARE {
                return Ok(balance);
            }
            ensure!(
                Instant::now() < give_up_at,
                "{} in all, expected {}",
                dollars(total),
                dollars(HOST_SHARE)
            );
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    async fn nothing_twice(
        &self,
        page: &Opened,
        row: &Value,
        charged: &Charged,
        balance: Option<Balance>,
    ) -> anyhow::Result<String> {
        match self.app.approve(page.booking.id).await {
            Err(Error::NotAwaitingApproval) => {}
            Err(problem) => bail!("approving again answered: {problem}"),
            Ok(()) => bail!("approving again was accepted"),
        }
        self.app.payment_job().await?;
        ensure!(
            self.app.row(page.booking.id).await? == *row,
            "our database changed"
        );
        ensure!(
            self.stripe.charged_once(&page.session_id).await? == *charged,
            "Stripe's record of the payment changed"
        );
        let now = self.stripe.host_balance().await?;
        let before = balance.context("the host's balance was not right to begin with")?;
        let total = now.pending + now.available;
        ensure!(
            total == before.pending + before.available,
            "the host's balance changed to {}",
            dollars(total)
        );
        Ok(format!(
            "second approval refused, still 1 charge, 1 transfer and {} for the host",
            dollars(total)
        ))
    }

    async fn prove_declined(&mut self, page: &Opened) {
        let released = async {
            self.app.decline(page.booking.id).await?;
            self.settled(page, "declined", "released").await?;
            self.stripe.released(&page.session_id).await
        }
        .await;
        self.report.record(Check::DeclinedReleased, released);
    }

    async fn prove_unanswered(&mut self, page: &Opened) {
        let expired = self.leave_unanswered(page).await;
        self.report.record(Check::UnansweredExpired, expired);
        let released = self.stripe.released(&page.session_id).await;
        self.report.record(Check::UnansweredReleased, released);
    }

    async fn leave_unanswered(&self, page: &Opened) -> anyhow::Result<String> {
        self.app.run_out_of_answering_time(page.booking.id).await?;
        self.app.trip_updates_job().await?;
        let row = self.settled(page, "cancelled", "released").await?;
        ensure!(
            row["cancelled_by"] == "expired",
            "the booking ended as {}",
            row["cancelled_by"]
        );
        Ok(format!("booking {} cancelled as expired", page.booking.id))
    }

    async fn prove_lost_hold(&mut self, page: &Opened) {
        let ended = self.lose_the_hold(page).await;
        self.report.record(Check::LostHoldEnded, ended);
        let notices = self.both_have_a_notice(page).await;
        self.report.record(Check::LostHoldNotices, notices);
    }

    async fn lose_the_hold(&self, page: &Opened) -> anyhow::Result<String> {
        let intent = self.stripe.intent_of(&page.session_id).await?;
        self.stripe.cancel_hold(&intent).await?;
        match self.app.approve(page.booking.id).await {
            Err(Error::PaymentFailed) => {}
            Err(problem) => bail!("the host was told: {problem}"),
            Ok(()) => bail!("the host was told the booking is on"),
        }
        let row = self.settled(page, "cancelled", "released").await?;
        ensure!(
            row["cancelled_by"] == "payment_failed",
            "the booking ended as {}",
            row["cancelled_by"]
        );
        self.stripe.released(&page.session_id).await
    }

    async fn both_have_a_notice(&self, page: &Opened) -> anyhow::Result<String> {
        self.app.trip_updates_job().await?;
        let mut titles = Vec::new();
        for (name, account_id) in [
            ("guest", page.booking.guest_id),
            ("host", self.app.host_id()),
        ] {
            let title = self
                .app
                .notice(account_id, page.booking.id, NOTICE_KIND)
                .await?
                .with_context(|| format!("the {name} has no notice"))?;
            titles.push(format!("{name}: {title}"));
        }
        Ok(titles.join("; "))
    }

    async fn close_everything(&self) -> anyhow::Result<String> {
        let (mut pages, mut holds) = (0, 0);
        let mut problems = Vec::new();
        for session_id in self.app.every_page().await? {
            match self.stripe.close(&session_id).await {
                Ok(Closed::Already) => {}
                Ok(Closed::Page) => pages += 1,
                Ok(Closed::Hold) => holds += 1,
                Err(problem) => problems.push(format!("{problem:#}")),
            }
        }
        ensure!(problems.is_empty(), "{}", problems.join("; "));
        Ok(format!("closed {pages} pages and cancelled {holds} holds"))
    }
}

fn our_fee(charged: &Charged) -> anyhow::Result<String> {
    ensure!(
        charged.fee_cents == FEE,
        "{} is {}, expected {}",
        charged.fee,
        dollars(charged.fee_cents),
        dollars(FEE)
    );
    Ok(format!("{} for {}", charged.fee, dollars(FEE)))
}

fn references_saved(row: &Value, charged: &Charged) -> anyhow::Result<String> {
    for (field, wanted) in [
        ("payment_intent_id", &charged.intent),
        ("charge_id", &charged.charge),
        ("transfer_id", &charged.transfer),
    ] {
        let saved = saved_text(row, field)?;
        ensure!(
            saved == *wanted,
            "{field} is {saved}, but Stripe says {wanted}"
        );
    }
    Ok(format!("{} {}", charged.charge, charged.transfer))
}

fn charge_time(
    row: &Value,
    charged: &Charged,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> anyhow::Result<String> {
    let saved = saved_time(row, "charged_at")?;
    let times = format!(
        "charge.created {}, balance transaction {}, saved {}, host approved between {} and {}",
        shown(charged.held_at),
        shown(charged.charged_at),
        shown(saved),
        shown(from),
        shown(to)
    );
    let during_approval = saved >= from - CLOCK_DIFFERENCE && saved <= to + CLOCK_DIFFERENCE;
    ensure!(during_approval && saved == charged.charged_at, "{times}");
    Ok(times)
}

async fn prove(
    options: &Options,
    key: &str,
    client: Client,
    [app_database, admin_database]: [PgConnectOptions; 2],
) -> bool {
    let mut report = Report::default();
    let started = App::start(key, &client, app_database, admin_database).await;
    let (app, account_id) = match started {
        Ok(started) => started,
        Err(problem) => {
            report.record(Check::HostReady, Err(problem));
            return report.finish();
        }
    };
    report.record(Check::HostReady, Ok(account_id.clone()));
    let mut proof = Proof {
        app,
        stripe: StripeSide::new(&client, account_id),
        report,
    };
    let stopped = tokio::select! {
        outcome = proof.run(options) => outcome.err().map(|problem| format!("{problem:#}")),
        _ = tokio::signal::ctrl_c() => Some("interrupted".to_owned()),
    };
    if let Some(reason) = stopped {
        println!("Stopped early: {reason}");
    }
    let closed = proof.close_everything().await;
    proof.report.record(Check::NothingLeftOpen, closed);
    proof.report.finish()
}

fn setting(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[tokio::main]
async fn main() -> ExitCode {
    logging::configure(None);
    let allowed = (|| {
        let options = options(std::env::args().skip(1))?;
        let key = sandbox_key(setting(KEY_VARIABLE))?;
        let app = throwaway_database(APP_DATABASE_VARIABLE, setting(APP_DATABASE_VARIABLE))?;
        let admin = throwaway_database(ADMIN_DATABASE_VARIABLE, setting(ADMIN_DATABASE_VARIABLE))?;
        Ok::<_, String>((options, key, [app, admin]))
    })();
    let (options, key, databases) = match allowed {
        Ok(allowed) => allowed,
        Err(reason) => {
            eprintln!("{reason}");
            return ExitCode::from(2);
        }
    };
    let client = Client::new(key.clone());
    if prove(&options, &key, client, databases).await {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

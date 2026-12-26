use std::time::Duration;

use anyhow::{Context, ensure};
use serde_json::Value;
use tokio::time::Instant;

use crate::report::Check;
use crate::sandbox::{FAILING_BANK_CODE, dollars};
use crate::stripe_side::Payout;
use crate::{HOST_SHARE, LOOK_EVERY, Opened, Proof, SETTLES_WITHIN};

const BANK_ANSWERS_WITHIN: Duration = Duration::from_secs(5 * 60);
const BANK_NOTICE_KIND: &str = "payout_setup_needed";
const ON_ITS_WAY: [&str; 2] = ["sent", "paid"];

fn payout_is(row: &Value, wanted: &str) -> anyhow::Result<()> {
    ensure!(
        row["status"] == wanted,
        "the payout is {}, expected {wanted}, last problem {}",
        row["status"],
        row["last_error"]
    );
    Ok(())
}

impl Proof {
    pub async fn prove_paid_out(&mut self, page: &Opened) {
        let early = self.not_paid_early(page).await;
        if !self.report.record(Check::PayoutNotEarly, early) {
            return;
        }
        let sent = self.pay_out(page).await;
        if !self.report.record(Check::PayoutSent, sent) {
            return;
        }
        let once = self.paid_out_once(page).await;
        self.report.record(Check::PayoutOnce, once);
    }

    async fn not_paid_early(&self, page: &Opened) -> anyhow::Result<String> {
        let booking_id = page.booking.id;
        self.app.payout_job(booking_id).await?;
        payout_is(&self.app.payout_row(booking_id).await?, "waiting")?;
        self.no_payout(page).await?;
        Ok(format!(
            "check-in is {}, no payout at Stripe",
            page.booking.starts_on
        ))
    }

    async fn no_payout(&self, page: &Opened) -> anyhow::Result<()> {
        let payouts = self.stripe.payouts_of(page.booking.id).await?;
        ensure!(payouts.is_empty(), "Stripe already has {payouts:?}");
        Ok(())
    }

    async fn only_payout(&self, page: &Opened) -> anyhow::Result<Payout> {
        let mut payouts = self.stripe.payouts_of(page.booking.id).await?;
        let payout = payouts.pop().context("Stripe has no payout for the stay")?;
        ensure!(payouts.is_empty(), "Stripe has more than one payout");
        ensure!(
            payout.cents == HOST_SHARE,
            "{} is {}, expected {}",
            payout.id,
            dollars(payout.cents),
            dollars(HOST_SHARE)
        );
        Ok(payout)
    }

    async fn payout_reaches(
        &self,
        page: &Opened,
        wanted: &[&str],
        limit: Duration,
    ) -> anyhow::Result<Value> {
        let give_up_at = Instant::now() + limit;
        loop {
            self.app.payout_job(page.booking.id).await?;
            let row = self.app.payout_row(page.booking.id).await?;
            let status = row["status"].as_str().unwrap_or_default();
            if wanted.contains(&status) {
                return Ok(row);
            }
            ensure!(
                Instant::now() < give_up_at,
                "the payout is {status}, waiting for {}, last problem {}",
                row["waiting_for"],
                row["last_error"]
            );
            tokio::time::sleep(LOOK_EVERY).await;
        }
    }

    async fn pay_out(&self, page: &Opened) -> anyhow::Result<String> {
        self.app.move_check_in(page.booking.id, 10).await?;
        let row = self
            .payout_reaches(page, &ON_ITS_WAY, SETTLES_WITHIN)
            .await?;
        let payout = self.only_payout(page).await?;
        ensure!(
            row["payout_id"] == payout.id,
            "our database names another payout: {}",
            row["payout_id"]
        );
        Ok(format!(
            "{} for {}, {}",
            payout.id,
            dollars(payout.cents),
            payout.status
        ))
    }

    async fn paid_out_once(&self, page: &Opened) -> anyhow::Result<String> {
        let before = self.only_payout(page).await?;
        for _ in 0..3 {
            self.app.payout_job(page.booking.id).await?;
        }
        let after = self.only_payout(page).await?;
        ensure!(before.id == after.id, "{} became {}", before.id, after.id);
        let row = self.app.payout_row(page.booking.id).await?;
        ensure!(row["attempts"] == 1, "{} attempts", row["attempts"]);
        let balance = self.stripe.host_balance().await?;
        let left = balance.pending + balance.available;
        ensure!(left == 0, "the host still has {} at Stripe", dollars(left));
        Ok(format!("still only {}, {} left", after.id, dollars(left)))
    }

    pub async fn prove_refused_by_bank(&mut self, page: &Opened) {
        let refused = self.refuse_at_the_bank(page).await;
        let (failing_bank, outcome) = match refused {
            Ok((bank, detail)) => (Some(bank), Ok(detail)),
            Err(problem) => (None, Err(problem)),
        };
        self.report.record(Check::BankRefused, outcome);
        let Some(failing_bank) = failing_bank else {
            return;
        };
        let left_alone = self.not_tried_again(page).await;
        self.report.record(Check::BankNotTriedAgain, left_alone);
        let paid = self.pay_after_new_bank(page, &failing_bank).await;
        self.report.record(Check::PaidAfterNewBank, paid);
    }

    async fn refuse_at_the_bank(&self, page: &Opened) -> anyhow::Result<(String, String)> {
        self.approve_and_charge(page).await?;
        let failing_bank = self.stripe.use_a_failing_bank().await?;
        self.app.move_check_in(page.booking.id, 15).await?;
        let row = self
            .payout_reaches(page, &["failed"], BANK_ANSWERS_WITHIN)
            .await?;
        let payout = self.only_payout(page).await?;
        ensure!(
            payout.status == "failed" && payout.failure_code.as_deref() == Some(FAILING_BANK_CODE),
            "Stripe says {payout:?}"
        );
        ensure!(
            row["failed_payout_id"] == payout.id && row["failed_bank_id"] == failing_bank,
            "our database names another payout or bank"
        );
        let notice = self
            .app
            .notice(self.app.host_id(), page.booking.id, BANK_NOTICE_KIND)
            .await?
            .context("the host has no notice")?;
        let detail = format!("{} {FAILING_BANK_CODE}, host: {notice}", payout.id);
        Ok((failing_bank, detail))
    }

    async fn not_tried_again(&self, page: &Opened) -> anyhow::Result<String> {
        self.app.payout_job(page.booking.id).await?;
        payout_is(&self.app.payout_row(page.booking.id).await?, "failed")?;
        let payout = self.only_payout(page).await?;
        Ok(format!("still only {}", payout.id))
    }

    async fn pay_after_new_bank(
        &self,
        page: &Opened,
        failing_bank: &str,
    ) -> anyhow::Result<String> {
        self.stripe.go_back_to_the_other_bank(failing_bank).await?;
        let row = self
            .payout_reaches(page, &ON_ITS_WAY, BANK_ANSWERS_WITHIN)
            .await?;
        let payouts = self.stripe.payouts_of(page.booking.id).await?;
        let alive: Vec<&Payout> = payouts
            .iter()
            .filter(|payout| payout.status != "failed")
            .collect();
        ensure!(
            payouts.len() == 2 && alive.len() == 1,
            "Stripe says {payouts:?}"
        );
        ensure!(
            alive[0].cents == HOST_SHARE && row["payout_id"] == alive[0].id,
            "the second payout is {:?}",
            alive[0]
        );
        Ok(format!("{} for {}", alive[0].id, dollars(alive[0].cents)))
    }

    pub async fn prove_last_minute(&mut self, page: &Opened) {
        let waits = self.wait_for_clearing(page).await;
        self.report.record(Check::LastMinuteWaits, waits);
    }

    async fn wait_for_clearing(&self, page: &Opened) -> anyhow::Result<String> {
        self.approve_and_charge(page).await?;
        self.app.move_check_in(page.booking.id, 5).await?;
        self.app.payout_job(page.booking.id).await?;
        let row = self.app.payout_row(page.booking.id).await?;
        payout_is(&row, "waiting")?;
        ensure!(
            row["waiting_for"] == "clearing",
            "the payout waits for {}, last problem {}",
            row["waiting_for"],
            row["last_error"]
        );
        self.no_payout(page).await?;
        let balance = self.stripe.host_balance().await?;
        Ok(format!(
            "{} still clearing, no payout at Stripe",
            dollars(balance.pending)
        ))
    }
}

use std::sync::Arc;
use std::time::Duration;

use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

use super::steps::{Circumstances, Seen, Step, next_step};
use super::store::{Claim, Claimed};
use super::stripe::{Money, definite_refusal};
use super::{Error, HostPayout, PayoutStatus, PostgresStore, StripeGateway, WaitingFor};
use crate::guest_payments::{Held, finish_even_if_caller_leaves};
use crate::host_payouts::{self, GuestPayments};

const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(90);
const BATCH_SIZE: i32 = 100;
const WAIT_FOR_LEASE: Duration = Duration::from_secs(5);
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(200);
const MOST_STEPS: usize = 8;
const MOST_SECOND_LOOKS: usize = 1;

enum Taken {
    LookAgain,
    Finished,
}

#[derive(Clone)]
pub struct Service {
    store: PostgresStore,
    gateway: StripeGateway,
    switch: GuestPayments,
    accounts: Arc<host_payouts::Service>,
    may_use_stripe: bool,
}

impl Service {
    pub fn new(
        store: PostgresStore,
        gateway: StripeGateway,
        switch: GuestPayments,
        accounts: Arc<host_payouts::Service>,
        may_use_stripe: bool,
    ) -> Self {
        Self {
            store,
            gateway,
            switch,
            accounts,
            may_use_stripe,
        }
    }

    pub async fn payouts_of(&self, host_id: Uuid) -> Result<Vec<HostPayout>, Error> {
        self.store
            .payouts(host_id, None, self.sends_for(host_id))
            .await
    }

    pub async fn payout_of(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
    ) -> Result<Option<HostPayout>, Error> {
        let mut found = self
            .store
            .payouts(host_id, Some(booking_id), self.sends_for(host_id))
            .await?;
        Ok(found.pop())
    }

    pub async fn bank_details_link(&self, host_id: Uuid) -> Result<Option<String>, Error> {
        if !self.may_use_stripe {
            return Err(Error::Other("the Stripe key cannot be used".to_owned()));
        }
        match self.accounts.account_settings_link(host_id).await {
            Ok(url) => Ok(Some(url)),
            Err(host_payouts::Error::Off) => Ok(None),
            Err(error) => Err(Error::Other(error.to_string())),
        }
    }

    pub(super) async fn booking_of(&self, payout_id: &str) -> Result<Option<Uuid>, Error> {
        if !self.may_use_stripe || payout_id.is_empty() {
            return Ok(None);
        }
        self.store.booking_of(payout_id).await
    }

    fn sends_for(&self, host_id: Uuid) -> bool {
        self.may_use_stripe && self.switch.on_for(host_id)
    }

    fn circumstances(&self, claim: &Claim) -> Circumstances {
        let stopped_by_hand =
            claim.status == PayoutStatus::Failed && claim.failed_bank_id.is_none();
        Circumstances {
            may_send: claim.is_due
                && claim.hold.is_empty()
                && !stopped_by_hand
                && self.sends_for(claim.host_id),
            sending_too_long: claim.sending_too_long,
        }
    }

    pub async fn settle(&self, booking_id: Uuid) -> Result<(), Error> {
        if !self.may_use_stripe {
            return Ok(());
        }
        let service = self.clone();
        finish_even_if_caller_leaves(async move {
            let held = Held {
                booking_id,
                lease: Uuid::new_v4(),
            };
            let give_up_at = Instant::now() + WAIT_FOR_LEASE;
            let claim = loop {
                match service.store.claim(held).await? {
                    Claimed::NoPayout => return Ok(()),
                    Claimed::Yes(claim) => break claim,
                    Claimed::Busy if Instant::now() >= give_up_at => return Err(Error::Busy),
                    Claimed::Busy => tokio::time::sleep(LOOK_AGAIN_AFTER).await,
                }
            };
            let worked = service.work(held, claim).await;
            let problem = worked.as_ref().err().map(Error::to_string);
            service
                .store
                .free(held, &problem.unwrap_or_default())
                .await?;
            worked
        })
        .await
    }

    async fn work(&self, held: Held, first: Box<Claim>) -> Result<(), Error> {
        let mut claim = first;
        let mut second_looks = 0;
        for _ in 0..MOST_STEPS {
            let now = self.circumstances(&claim);
            let only_waits = matches!(claim.status, PayoutStatus::Waiting | PayoutStatus::Failed);
            if only_waits && !now.may_send {
                return Ok(());
            }
            let seen = self.gateway.payout_for(held.booking_id, &claim).await?;
            let step = next_step(claim.status, &seen, now);
            let sending = step == Step::TryToSend;
            match self.take(held, &claim, seen, step).await {
                Ok(Taken::Finished) => return Ok(()),
                Ok(Taken::LookAgain) | Err(Error::MovedOn) => {}
                Err(error @ (Error::Stripe { .. } | Error::TimedOut { .. }))
                    if sending
                        && second_looks < MOST_SECOND_LOOKS
                        && definite_refusal(&error).is_none() =>
                {
                    second_looks += 1;
                    tracing::warn!(booking_id = %held.booking_id, %error, "Looking the payout up again");
                }
                Err(error) => return Err(error),
            }
            claim = match self.store.claim(held).await? {
                Claimed::Yes(claim) => claim,
                Claimed::Busy => return Err(Error::Busy),
                Claimed::NoPayout => return Ok(()),
            };
        }
        Err(Error::Other("the payout kept changing".to_owned()))
    }

    async fn take(
        &self,
        held: Held,
        claim: &Claim,
        seen: Seen,
        step: Step,
    ) -> Result<Taken, Error> {
        let booking_id = held.booking_id;
        match (step, seen) {
            (Step::Wait, _) => Ok(Taken::Finished),
            (Step::Report(problem), _) => Err(Error::Other(problem)),
            (Step::RecordSent, Seen::Live { payout_id, .. }) => {
                self.store.record_sent(held, &payout_id).await?;
                Ok(Taken::LookAgain)
            }
            (Step::RecordPaid, _) => {
                self.store.record_paid(held).await?;
                Ok(Taken::Finished)
            }
            (
                Step::RecordFailed,
                Seen::Dead {
                    payout_id,
                    bank_id,
                    code,
                },
            ) => {
                self.store
                    .record_failed(held, &payout_id, &bank_id, &code)
                    .await?;
                tracing::error!(%booking_id, %payout_id, code, "A host payout did not reach the bank");
                Ok(Taken::Finished)
            }
            (Step::GiveUpSending, _) => {
                self.store.keep_waiting(held, None, false).await?;
                Ok(Taken::Finished)
            }
            (Step::TryToSend, _) => self.try_to_send(held, claim).await,
            (Step::RecordSent | Step::RecordFailed, _) => {
                Err(Error::Other("the payout had no details".to_owned()))
            }
        }
    }

    async fn try_to_send(&self, held: Held, claim: &Claim) -> Result<Taken, Error> {
        let booking_id = held.booking_id;
        let bank_id = match self.gateway.money_for(booking_id, claim).await? {
            Money::Ready { bank_id } => bank_id,
            Money::NotYet(reason) => {
                self.report_shortfall(booking_id, claim, reason);
                if claim.status != PayoutStatus::Sending || claim.sending_too_long {
                    self.store.keep_waiting(held, Some(reason), false).await?;
                }
                return Ok(Taken::Finished);
            }
        };
        let key = self.store.begin(held, &bank_id).await?;
        let error = match self.gateway.send(booking_id, claim, &key).await {
            Ok(payout_id) => {
                self.store.record_sent(held, &payout_id).await?;
                return Ok(Taken::LookAgain);
            }
            Err(error) => error,
        };
        let Some(reason) = definite_refusal(&error) else {
            return Err(error);
        };
        self.store.keep_waiting(held, Some(reason), true).await?;
        self.report_shortfall(booking_id, claim, reason);
        if reason == WaitingFor::Shortfall {
            return Ok(Taken::Finished);
        }
        self.accounts.check_account(&claim.account_id).await;
        Err(error)
    }

    fn report_shortfall(&self, booking_id: Uuid, claim: &Claim, reason: WaitingFor) {
        if reason == WaitingFor::Shortfall {
            tracing::error!(
                %booking_id,
                host_id = %claim.host_id,
                owed_cents = claim.amount_cents,
                "A host's Stripe balance is too low for a payout they are owed"
            );
        }
    }

    pub async fn check_payouts(&self) -> Result<usize, Error> {
        let due = self.store.due(BATCH_SIZE).await?;
        if !self.may_use_stripe {
            if !due.is_empty() {
                tracing::error!(
                    waiting = due.len(),
                    "Host payouts are waiting, but the Stripe key cannot be used"
                );
            }
            return Ok(0);
        }
        for booking_id in &due {
            match self.settle(*booking_id).await {
                Ok(()) | Err(Error::Busy) => {}
                Err(error) => tracing::error!(%booking_id, %error, "Check host payout"),
            }
        }
        Ok(due.len())
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval_at(Instant::now() + FIRST_CHECK_AFTER, CHECK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.check_payouts().await {
                tracing::error!(%error, "Check host payouts");
            }
        }
    }
}

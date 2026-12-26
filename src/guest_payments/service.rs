use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::Instrument;
use uuid::Uuid;

use super::steps::{Circumstances, Seen, Step, next_step};
use super::store::{Claim, Claimed, Held};
use super::stripe::card_refused;
use super::{Error, PaymentSettler, PaymentStatus, PostgresStore, StripeGateway};
use crate::bookings::{self, BOOKING_EVENT_KIND, BookingEvent, Publisher, Status};
use crate::host_payouts::GuestPayments;
use crate::pricing;

const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
const FIRST_CHECK_AFTER: Duration = Duration::from_secs(60);
const BATCH_SIZE: i32 = 100;
const WAIT_FOR_LEASE: Duration = Duration::from_secs(5);
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(200);
const ANSWER_WITHIN: Duration = Duration::from_secs(40);
const PAGE_WAITS: Duration = Duration::from_secs(5);
const MOST_STEPS: usize = 10;
const MOST_CAPTURES: usize = 2;
const MOST_SECOND_LOOKS: usize = 2;

pub(crate) async fn finish_even_if_caller_leaves<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    tokio::spawn(work.in_current_span())
        .await
        .unwrap_or_else(|failure| Err(Error::Other(failure.to_string())))
}

fn deserves_a_second_look(step: Step, error: &Error) -> bool {
    matches!(error, Error::Stripe { .. } | Error::TimedOut { .. })
        && matches!(step, Step::Capture | Step::EndCheckout | Step::ReleaseHold)
}

#[derive(Clone)]
pub struct Service {
    store: PostgresStore,
    gateway: StripeGateway,
    switch: GuestPayments,
    publisher: Arc<dyn Publisher>,
    may_use_stripe: bool,
}

impl Service {
    pub fn new(
        store: PostgresStore,
        gateway: StripeGateway,
        switch: GuestPayments,
        publisher: Arc<dyn Publisher>,
        may_use_stripe: bool,
    ) -> Self {
        Self {
            store,
            gateway,
            switch,
            publisher,
            may_use_stripe,
        }
    }

    pub async fn takes_payment(&self, listing_id: Uuid) -> Result<bool, Error> {
        if !self.switch.on_for_anyone() {
            return Ok(false);
        }
        let host_id = self.store.paid_place_host(listing_id).await?;
        Ok(host_id.is_some_and(|host_id| self.switch.on_for(host_id)))
    }

    pub async fn can_charge(&self, listing_id: Uuid) -> Result<bool, Error> {
        Ok(self.may_use_stripe && self.takes_payment(listing_id).await?)
    }

    pub async fn open_checkout(&self, guest_id: Uuid, booking_id: Uuid) -> Result<String, Error> {
        let service = self.clone();
        finish_even_if_caller_leaves(async move {
            let held = Held {
                booking_id,
                lease: booking_id,
            };
            let opened = service.open_and_save(guest_id, held).await;
            if let Err(error) = &opened {
                tracing::error!(%booking_id, %error, "Open checkout");
                service.store.finish_release(held).await?;
            }
            let problem = opened.as_ref().err().map(Error::to_string);
            service
                .store
                .free(held, &problem.unwrap_or_default())
                .await?;
            opened
        })
        .await
    }

    async fn open_and_save(&self, guest_id: Uuid, held: Held) -> Result<String, Error> {
        let checkout = self.store.checkout(guest_id, held.booking_id).await?;
        let opened = self.gateway.open_checkout(&checkout, Utc::now()).await?;
        self.store.save_checkout(held, &opened.session_id).await?;
        Ok(opened.url)
    }

    pub async fn continue_checkout(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
    ) -> Result<Option<String>, Error> {
        let Some(session_id) = self.store.open_session(guest_id, booking_id).await? else {
            return Ok(None);
        };
        let seen = self
            .gateway
            .look(booking_id, Some(&session_id), None)
            .await?;
        match seen {
            Seen::Open { url } if !url.is_empty() => Ok(Some(url)),
            _ => {
                self.settle(booking_id, false).await?;
                Ok(None)
            }
        }
    }

    pub async fn settle(&self, booking_id: Uuid, end_checkout: bool) -> Result<(), Error> {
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
                    Claimed::NoPayment | Claimed::Closed => return Ok(()),
                    Claimed::Yes(claim) => break claim,
                    Claimed::Busy if Instant::now() >= give_up_at => return Err(Error::Busy),
                    Claimed::Busy => tokio::time::sleep(LOOK_AGAIN_AFTER).await,
                }
            };
            let worked = service.work(held, claim, end_checkout).await;
            let problem = worked.as_ref().err().map(Error::to_string);
            service
                .store
                .free(held, &problem.unwrap_or_default())
                .await?;
            worked
        })
        .await
    }

    async fn work(&self, held: Held, first: Claim, end_checkout: bool) -> Result<(), Error> {
        let mut claim = first;
        let mut capture_refused = false;
        let mut captures = 0;
        let mut second_looks = 0;
        let mut last_unknown = None;
        for _ in 0..MOST_STEPS {
            let seen = self
                .gateway
                .look(
                    held.booking_id,
                    claim.session_id.as_deref(),
                    claim.intent_id.as_deref(),
                )
                .await?;
            if seen == Seen::HoldLost && claim.payment != PaymentStatus::Capturing {
                tracing::error!(booking_id = %held.booking_id, "A card hold was lost before any charge");
            }
            let now = Circumstances {
                end_checkout,
                out_of_time: claim.out_of_time,
                capture_refused,
            };
            let step = next_step(claim.payment, claim.booking, &seen, now);
            if step == Step::Capture {
                if captures == MOST_CAPTURES {
                    return Err(last_unknown.unwrap_or(Error::MovedOn));
                }
                captures += 1;
            }
            match self.take(held, &claim, &seen, step).await {
                Ok(Taken::Finished) => return Ok(()),
                Ok(Taken::LookAgain) | Err(Error::MovedOn) => {}
                Err(error) if step == Step::Capture && card_refused(&error) => {
                    tracing::warn!(booking_id = %held.booking_id, %error, "Card charge refused");
                    capture_refused = true;
                }
                Err(error)
                    if second_looks < MOST_SECOND_LOOKS && deserves_a_second_look(step, &error) =>
                {
                    second_looks += 1;
                    tracing::warn!(booking_id = %held.booking_id, %error, "Looking the payment up again");
                    last_unknown = Some(error);
                }
                Err(error) => return Err(error),
            }
            claim = match self.store.claim(held).await? {
                Claimed::Yes(claim) => claim,
                Claimed::Busy => return Err(Error::Busy),
                Claimed::NoPayment | Claimed::Closed => return Ok(()),
            };
        }
        Err(last_unknown.unwrap_or_else(|| Error::Other("the payment kept changing".to_owned())))
    }

    async fn take(
        &self,
        held: Held,
        claim: &Claim,
        seen: &Seen,
        step: Step,
    ) -> Result<Taken, Error> {
        let booking_id = held.booking_id;
        match (step, seen) {
            (Step::Wait, _) => return Ok(Taken::Finished),
            (Step::WaitAndReport(problem), Seen::Unexpected { state }) => {
                return Err(Error::Other(format!("{problem}: {state:?}")));
            }
            (Step::WaitAndReport(problem), _) => return Err(Error::Other(problem.to_owned())),
            (Step::EndCheckout, _) => {
                if let Some(session_id) = &claim.session_id {
                    self.gateway.end_checkout(session_id).await?;
                }
            }
            (
                Step::RecordHold,
                Seen::Held {
                    intent_id,
                    charge_id,
                }
                | Seen::Charged {
                    intent_id,
                    charge_id,
                    ..
                },
            ) => {
                let status = self.store.record_hold(held, intent_id, charge_id).await?;
                self.publish(claim.guest_id, booking_id, status);
            }
            (Step::Capture, _) => {
                let key = self.store.begin_capture(held).await?;
                if let Seen::Held { intent_id, .. } = seen {
                    self.gateway.capture(intent_id, &key).await?;
                }
            }
            (
                Step::RecordCharge,
                Seen::Charged {
                    charge_id,
                    transfer_id,
                    charged_at,
                    ..
                },
            ) => {
                let refund_due = self
                    .store
                    .record_charge(held, charge_id, transfer_id, *charged_at)
                    .await?;
                if refund_due {
                    tracing::error!(
                        %booking_id,
                        "A guest was charged for a booking that is over: a full refund is due"
                    );
                }
                let complete = !transfer_id.is_empty() && charged_at.is_some();
                if claim.payment != PaymentStatus::Paid {
                    self.publish(claim.guest_id, booking_id, claim.booking);
                    if !complete {
                        return Ok(Taken::LookAgain);
                    }
                } else if !complete && claim.out_of_time {
                    return Err(Error::Other(
                        "Stripe has not given the transfer or the time of a charge".to_owned(),
                    ));
                }
                return Ok(Taken::Finished);
            }
            (Step::FailWithHold | Step::FailWithoutHold, _) => {
                self.store.fail(held, step == Step::FailWithoutHold).await?;
                for account_id in [claim.guest_id, claim.host_id] {
                    self.publish(account_id, booking_id, Status::Cancelled);
                }
            }
            (Step::ReleaseHold, _) => {
                let key = self.store.begin_release(held).await?;
                if let Seen::Held { intent_id, .. } = seen {
                    self.gateway.release(intent_id, &key).await?;
                }
            }
            (Step::FinishRelease, _) => {
                self.store.finish_release(held).await?;
                self.publish(claim.guest_id, booking_id, Status::Cancelled);
                return Ok(Taken::Finished);
            }
            (Step::RecordHold | Step::RecordCharge, _) => {
                return Err(Error::Other("the payment had no details".to_owned()));
            }
        }
        Ok(Taken::LookAgain)
    }

    fn publish(&self, account_id: Uuid, booking_id: Uuid, status: Status) {
        self.publisher.publish(
            account_id,
            BOOKING_EVENT_KIND,
            &BookingEvent { booking_id, status },
        );
    }

    async fn settle_or_leave_to_the_job(&self, booking_id: Uuid, limit: Duration) {
        let problem = match tokio::time::timeout(limit, self.settle(booking_id, false)).await {
            Ok(Ok(())) => return,
            Ok(Err(error)) => error.to_string(),
            Err(_) => "Stripe took too long".to_owned(),
        };
        tracing::error!(%booking_id, problem, "Guest payment is left to the next check");
    }

    pub async fn check_open_payments(&self) -> Result<usize, Error> {
        let due = self.store.due(BATCH_SIZE).await?;
        if !self.may_use_stripe {
            if !due.is_empty() {
                tracing::error!(
                    waiting = due.len(),
                    "Guest payments are waiting, but the Stripe key cannot be used"
                );
            }
            return Ok(0);
        }
        for booking_id in &due {
            match self.settle(*booking_id, false).await {
                Ok(()) | Err(Error::Busy) => {}
                Err(error) => tracing::error!(%booking_id, %error, "Check guest payment"),
            }
        }
        Ok(due.len())
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval_at(Instant::now() + FIRST_CHECK_AFTER, CHECK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.check_open_payments().await {
                tracing::error!(%error, "Check open guest payments");
            }
        }
    }

    pub(super) async fn booking_in(
        &self,
        kind: &str,
        object_id: &str,
    ) -> Result<Option<Uuid>, Error> {
        if !self.may_use_stripe || object_id.is_empty() {
            return Ok(None);
        }
        match self.store.booking_of(object_id).await? {
            Some(booking_id) => Ok(Some(booking_id)),
            None => self.gateway.booking_named_by(kind, object_id).await,
        }
    }
}

enum Taken {
    LookAgain,
    Finished,
}

impl PaymentSettler for Service {
    fn settle_soon(&self, booking_ids: Vec<Uuid>) {
        if booking_ids.is_empty() || !self.may_use_stripe {
            return;
        }
        let service = self.clone();
        tokio::spawn(
            async move {
                for booking_id in booking_ids {
                    service
                        .settle_or_leave_to_the_job(booking_id, ANSWER_WITHIN)
                        .await;
                }
            }
            .in_current_span(),
        );
    }
}

#[async_trait]
impl pricing::GuestPayments for Service {
    async fn takes_payment(&self, listing_id: Uuid) -> anyhow::Result<bool> {
        Ok(Service::takes_payment(self, listing_id).await?)
    }
}

#[async_trait]
impl bookings::GuestPayments for Service {
    async fn takes_payment(&self, listing_id: Uuid) -> anyhow::Result<bool> {
        Ok(Service::takes_payment(self, listing_id).await?)
    }

    async fn can_charge(&self, listing_id: Uuid) -> anyhow::Result<bool> {
        Ok(Service::can_charge(self, listing_id).await?)
    }

    async fn open_checkout(&self, guest_id: Uuid, booking_id: Uuid) -> anyhow::Result<String> {
        Ok(Service::open_checkout(self, guest_id, booking_id).await?)
    }

    async fn continue_checkout(
        &self,
        guest_id: Uuid,
        booking_id: Uuid,
    ) -> anyhow::Result<Option<String>> {
        Ok(Service::continue_checkout(self, guest_id, booking_id).await?)
    }

    async fn end_checkout(&self, booking_id: Uuid) -> anyhow::Result<()> {
        Ok(self.settle(booking_id, true).await?)
    }

    async fn charge_or_release(&self, booking_id: Uuid) {
        self.settle_or_leave_to_the_job(booking_id, ANSWER_WITHIN)
            .await;
    }

    async fn look_again(&self, guest_id: Uuid, booking_id: Uuid) {
        match self.store.looked_at_just_now(guest_id, booking_id).await {
            Ok(true) => {}
            Ok(false) => {
                self.settle_or_leave_to_the_job(booking_id, PAGE_WAITS)
                    .await;
            }
            Err(error) => tracing::error!(%booking_id, %error, "Check guest payment"),
        }
    }

    fn release_soon(&self, booking_id: Uuid) {
        self.settle_soon(vec![booking_id]);
    }
}

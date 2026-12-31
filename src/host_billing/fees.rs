use std::time::Duration;

use async_trait::async_trait;
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

use super::service::{detached, finish_even_if_caller_leaves, within_stripe_timeout};
use super::{
    Account, Charge, ChargeFor, Error, FailedCharge, FeeResult, HostFeeReverser, PayWith,
    STATUS_CHARGED, STATUS_FAILED, STATUS_REVERSED, Service,
};
use crate::fees;

const RETRY_EVERY: Duration = Duration::from_secs(15 * 60);
const RETRY_AFTER: Duration = Duration::from_secs(60 * 60);
const RETRY_BATCH_SIZE: i64 = 50;
const SMALLEST_CARD_CHARGE_CENTS: i64 = 50;
const REVERSE_TRIES: usize = 3;

impl Service {
    pub async fn charge(
        &self,
        host_id: Uuid,
        booking_id: Uuid,
        base_cents: i64,
        currency: &str,
    ) -> Result<(), Error> {
        let service = self.clone();
        let currency = currency.to_owned();
        finish_even_if_caller_leaves(async move {
            let existing = service.store.charge(host_id, booking_id).await?;
            if existing
                .as_ref()
                .is_some_and(|existing| existing.status != STATUS_FAILED)
            {
                return Ok(());
            }
            let mut charge = Charge {
                booking_id,
                host_id,
                base_cents,
                amount_cents: fees::host_booking_fee(base_cents),
                currency,
                attempts: 1,
                ..Charge::default()
            };
            if let Some(existing) = existing {
                charge.attempts = existing.attempts + 1;
                charge.created_at = existing.created_at;
            }
            service.attempt(charge, PayWith::ListingCard).await
        })
        .await
    }

    async fn attempt(&self, mut charge: Charge, pay_with: PayWith) -> Result<(), Error> {
        if charge.amount_cents < SMALLEST_CARD_CHARGE_CENTS {
            charge.amount_cents = 0;
        }
        if !self.store.claim_charge(&charge).await? {
            return Ok(());
        }
        let account = match pay_with {
            PayWith::DefaultCard => self.store.account(charge.host_id).await?,
            PayWith::ListingCard => {
                self.store
                    .account_for(charge.host_id, ChargeFor::Booking(charge.booking_id))
                    .await?
            }
        }
        .filter(|account| !account.payment_method_id.is_empty());
        let Some(account) = account else {
            return self.fail(charge, Error::NoCard).await;
        };
        if charge.amount_cents == 0 {
            return self.succeed(charge, String::new()).await;
        }
        if charge.attempts > 1 {
            match self.find_fee(&account, &charge).await {
                Err(error) if error.is_outcome_unknown() => return Ok(()),
                Err(error) => {
                    let cause = Error::Other(format!("check the earlier attempt: {error}"));
                    return self.fail(charge, cause).await;
                }
                Ok(Some(taken)) => return self.succeed(charge, taken.payment_intent_id).await,
                Ok(None) => {}
            }
        }
        match self.charge_fee(&account, &charge).await {
            Err(error) if error.is_outcome_unknown() => {
                tracing::error!(
                    booking_id = %charge.booking_id,
                    host_id = %charge.host_id,
                    error = %error,
                    "Host fee outcome unknown, checking with Stripe on the next retry"
                );
                Ok(())
            }
            Err(error) => self.fail(charge, error).await,
            Ok(result) => self.succeed(charge, result.payment_intent_id).await,
        }
    }

    async fn find_fee(
        &self,
        account: &Account,
        charge: &Charge,
    ) -> Result<Option<FeeResult>, Error> {
        within_stripe_timeout(self.gateway.find_fee(account, charge), |cause| {
            Error::Other(format!("stripe find host fee: {cause}"))
        })
        .await
    }

    async fn charge_fee(&self, account: &Account, charge: &Charge) -> Result<FeeResult, Error> {
        let key = format!("host-fee-{}-{}", charge.booking_id, charge.attempts);
        within_stripe_timeout(self.gateway.charge_fee(account, charge, &key), |cause| {
            Error::charge_outcome_unknown("stripe charge host fee", cause)
        })
        .await
    }

    async fn succeed(&self, mut charge: Charge, payment_intent_id: String) -> Result<(), Error> {
        charge.status = STATUS_CHARGED.to_owned();
        charge.payment_intent_id = payment_intent_id.clone();
        charge.failure_reason = String::new();
        if self.store.settle_charge(&charge).await? {
            return Ok(());
        }
        let stored = self.store.charge(charge.host_id, charge.booking_id).await?;
        match stored {
            Some(mut stored) if stored.status == STATUS_REVERSED => {
                stored.payment_intent_id = payment_intent_id;
                self.refund(stored).await
            }
            _ => Ok(()),
        }
    }

    async fn fail(&self, mut charge: Charge, cause: Error) -> Result<(), Error> {
        if cause.is_card_refusal() {
            tracing::warn!(
                booking_id = %charge.booking_id,
                host_id = %charge.host_id,
                error = %cause,
                "Host fee charge failed"
            );
        } else {
            tracing::error!(
                booking_id = %charge.booking_id,
                host_id = %charge.host_id,
                error = %cause,
                "Host fee charge failed for a reason that is not the host's card"
            );
        }
        charge.status = STATUS_FAILED.to_owned();
        charge.failure_reason = cause.to_string();
        self.store.settle_charge(&charge).await?;
        Ok(())
    }

    pub async fn reverse(&self, host_id: Uuid, booking_id: Uuid) -> Result<(), Error> {
        let service = self.clone();
        finish_even_if_caller_leaves(async move {
            for _ in 0..REVERSE_TRIES {
                let Some(charge) = service.store.charge(host_id, booking_id).await? else {
                    return Ok(());
                };
                if charge.status == STATUS_REVERSED {
                    return Ok(());
                }
                if service.store.mark_reversed(&charge).await? {
                    return service.refund(charge).await;
                }
            }
            Err(Error::Other(format!(
                "host fee for booking {booking_id} kept changing while it was being reversed"
            )))
        })
        .await
    }

    async fn refund(&self, charge: Charge) -> Result<(), Error> {
        let intent_id = self.taken_fee(&charge).await?;
        if !intent_id.is_empty() {
            let key = format!("host-fee-refund-{}", charge.booking_id);
            self.gateway
                .refund(&intent_id, &key)
                .await
                .map_err(|error| Error::Other(format!("refund host fee: {error}")))?;
        } else if charge.claimed {
            return Ok(());
        }
        self.store.finish_refund(&charge).await
    }

    async fn taken_fee(&self, charge: &Charge) -> Result<String, Error> {
        if !charge.payment_intent_id.is_empty() {
            return Ok(charge.payment_intent_id.clone());
        }
        let Some(account) = self.store.account(charge.host_id).await? else {
            return Ok(String::new());
        };
        let taken = self.find_fee(&account, charge).await?;
        Ok(taken.unwrap_or_default().payment_intent_id)
    }

    pub(super) async fn retry_host(&self, host_id: Uuid, pay_with: PayWith) {
        let failed = self
            .store
            .failed_charges(RETRY_BATCH_SIZE, Duration::ZERO, Some(host_id))
            .await;
        match failed {
            Ok(failed) => self.retry_all(failed, pay_with).await,
            Err(error) => tracing::error!(error = %error, "List failed host fees"),
        }
    }

    async fn retry_all(&self, failed: Vec<FailedCharge>, pay_with: PayWith) {
        let service = self.clone();
        let finished = detached(async move {
            for item in failed {
                service.retry(item, pay_with).await;
            }
            Ok(())
        })
        .await;
        if let Err(error) = finished {
            tracing::error!(error = %error, "Retry host fee");
        }
    }

    pub async fn retry_failed(&self) -> Result<usize, Error> {
        let failed = self
            .store
            .failed_charges(RETRY_BATCH_SIZE, RETRY_AFTER, None)
            .await?;
        let count = failed.len();
        for item in failed {
            self.retry(item, PayWith::ListingCard).await;
        }
        Ok(count)
    }

    async fn retry(&self, item: FailedCharge, pay_with: PayWith) {
        let service = self.clone();
        let finished = finish_even_if_caller_leaves(async move {
            let Ok(Some(mut existing)) = service.store.charge(item.host_id, item.booking_id).await
            else {
                return Ok(());
            };
            if existing.status != STATUS_FAILED {
                return Ok(());
            }
            existing.attempts += 1;
            service.attempt(existing, pay_with).await
        })
        .await;
        if let Err(error) = finished {
            tracing::error!(booking_id = %item.booking_id, error = %error, "Retry host fee");
        }
    }

    pub async fn retry_refunds(&self) -> Result<usize, Error> {
        let due = self
            .store
            .due_refunds(RETRY_BATCH_SIZE, RETRY_AFTER)
            .await?;
        for item in &due {
            if let Err(error) = self.retry_refund(*item).await {
                tracing::error!(
                    booking_id = %item.booking_id,
                    host_id = %item.host_id,
                    error = %error,
                    "Retry host fee refund"
                );
            }
        }
        Ok(due.len())
    }

    async fn retry_refund(&self, item: FailedCharge) -> Result<(), Error> {
        let service = self.clone();
        finish_even_if_caller_leaves(async move {
            match service.store.charge(item.host_id, item.booking_id).await? {
                Some(charge) if charge.status == STATUS_REVERSED => service.refund(charge).await,
                _ => Ok(()),
            }
        })
        .await
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval_at(Instant::now() + RETRY_EVERY, RETRY_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.retry_failed().await {
                tracing::error!(error = %error, "Retry failed host fees");
            }
            if let Err(error) = self.retry_refunds().await {
                tracing::error!(error = %error, "Retry host fee refunds");
            }
        }
    }
}

#[async_trait]
impl HostFeeReverser for Service {
    async fn reverse(&self, host_id: Uuid, booking_id: Uuid) -> Result<(), Error> {
        Service::reverse(self, host_id, booking_id).await
    }
}

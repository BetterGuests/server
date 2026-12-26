use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::Instrument;
use uuid::Uuid;

use super::store::{Claim, SavedAccount};
use super::{
    Error, Event, EventHandler, GuestPayments, HostEmails, PostgresStore, SignUp, Status,
    StripeFailure, StripeGateway, TRANSFERS_CLOSED,
};

const STRIPE_TIMEOUT: Duration = Duration::from_secs(20);
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const WAIT_FOR_OTHER_CLICK: Duration = Duration::from_secs(10);
const LOOK_AGAIN_AFTER: Duration = Duration::from_millis(250);
const RECHECK_EVERY: Duration = Duration::from_secs(10 * 60);
const RECHECK_BATCH_SIZE: i32 = 50;
const PAYMENTS_PAGE: &str = "/hosting/payments";
const KEY_USED_FOR_ANOTHER_REQUEST: &str = "idempotency_error";

async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    tokio::time::timeout(limit, work)
        .await
        .unwrap_or_else(|_| Err(Error::Other("Stripe took too long".to_owned())))
}

async fn finish_even_if_caller_leaves<T: Send + 'static>(
    work: impl Future<Output = Result<T, Error>> + Send + 'static,
) -> Result<T, Error> {
    tokio::spawn(work.in_current_span())
        .await
        .unwrap_or_else(|failure| Err(Error::Other(failure.to_string())))
}

fn needs_new_key(error: &Error) -> bool {
    matches!(
        error,
        Error::Stripe { failure: StripeFailure::Api(refusal), .. }
            if refusal.code == KEY_USED_FOR_ANOTHER_REQUEST
    )
}

fn is_account_event(kind: &str) -> bool {
    kind == "account.updated"
        || kind.starts_with("v2.core.account.")
        || kind.starts_with("v2.core.account[")
}

fn is_checking(account: &SavedAccount) -> bool {
    let moving = |status: &str| matches!(status, "active" | "pending");
    !account.ready
        && !account.state.details_needed
        && moving(&account.state.transfers_status)
        && moving(&account.state.payouts_status)
}

#[derive(Clone)]
pub struct Service {
    store: PostgresStore,
    gateway: StripeGateway,
    emails: Arc<dyn HostEmails>,
    guest_payments: GuestPayments,
    page_url: String,
}

impl Service {
    pub fn new(
        store: PostgresStore,
        gateway: StripeGateway,
        emails: Arc<dyn HostEmails>,
        guest_payments: GuestPayments,
        web_url: &str,
    ) -> Self {
        Self {
            store,
            gateway,
            emails,
            guest_payments,
            page_url: format!("{}{PAYMENTS_PAGE}", web_url.trim().trim_end_matches('/')),
        }
    }

    pub async fn status(&self, host_id: Uuid) -> Result<Status, Error> {
        let guest_payments_on = self.guest_payments.on_for(host_id);
        let mut account = self.store.account(host_id).await?;
        if let Some(saved) = &account
            && guest_payments_on
            && saved.stale
            && !saved.ready
        {
            match within(STATUS_TIMEOUT, self.refresh(&saved.account_id)).await {
                Ok(()) => account = self.store.account(host_id).await?,
                Err(error) => {
                    tracing::warn!(%host_id, %error, "Showing the saved payment sign-up status");
                }
            }
        }
        Ok(Status {
            status: match &account {
                None => SignUp::NotStarted,
                Some(account) if account.ready => SignUp::Ready,
                Some(_) => SignUp::NeedsDetails,
            },
            stripe_is_checking: account.as_ref().is_some_and(is_checking),
            guest_payments_on,
        })
    }

    pub async fn sign_up(&self, host_id: Uuid) -> Result<String, Error> {
        if !self.guest_payments.on_for(host_id) {
            return Err(Error::Off);
        }
        let service = self.clone();
        finish_even_if_caller_leaves(async move {
            let account_id = service.account_for(host_id).await?;
            let (refreshed, link) = tokio::join!(
                within(STRIPE_TIMEOUT, service.refresh(&account_id)),
                within(
                    STRIPE_TIMEOUT,
                    service.gateway.sign_up_link(&account_id, &service.page_url)
                ),
            );
            if let Err(error) = refreshed {
                tracing::warn!(%host_id, %error, "Payment sign-up will be checked again later");
            }
            link
        })
        .await
    }

    async fn account_for(&self, host_id: Uuid) -> Result<String, Error> {
        let give_up_at = Instant::now() + WAIT_FOR_OTHER_CLICK;
        loop {
            match self.store.claim(host_id).await? {
                Claim::Known(account_id) => return Ok(account_id),
                Claim::Won { creation_key } => {
                    return self.create_account(host_id, creation_key).await;
                }
                Claim::Taken if Instant::now() >= give_up_at => return Err(Error::AlreadyStarting),
                Claim::Taken => tokio::time::sleep(LOOK_AGAIN_AFTER).await,
            }
        }
    }

    async fn create_account(&self, host_id: Uuid, creation_key: Uuid) -> Result<String, Error> {
        let created = within(STRIPE_TIMEOUT, async {
            let email = self
                .emails
                .verified_email(host_id)
                .await
                .map_err(|error| Error::Other(format!("find host email: {error:#}")))?
                .ok_or(Error::EmailNeeded)?;
            self.gateway
                .create_account(host_id, &email, creation_key)
                .await
        })
        .await;
        match created {
            Ok(account_id) => {
                self.store.save_account(host_id, &account_id).await?;
                Ok(account_id)
            }
            Err(error) => {
                self.store.release(host_id, needs_new_key(&error)).await?;
                Err(error)
            }
        }
    }

    pub async fn account_settings_link(&self, host_id: Uuid) -> Result<String, Error> {
        let account = self.store.account(host_id).await?.ok_or(Error::Off)?;
        within(STRIPE_TIMEOUT, async {
            if account.ready {
                self.gateway
                    .dashboard_link(&account.account_id, &self.page_url)
                    .await
            } else {
                self.gateway
                    .sign_up_link(&account.account_id, &self.page_url)
                    .await
            }
        })
        .await
    }

    pub async fn check_account(&self, account_id: &str) {
        if let Err(error) = within(STRIPE_TIMEOUT, self.refresh(account_id)).await {
            tracing::error!(%account_id, %error, "Recheck host Stripe account");
        }
    }

    async fn refresh(&self, account_id: &str) -> Result<(), Error> {
        let Some(read_at) = self.store.read_time(account_id).await? else {
            return Ok(());
        };
        let (state, manual_payouts) = tokio::join!(
            self.gateway.account_state(account_id),
            self.gateway.ensure_manual_payouts(account_id),
        );
        let state = state?;
        self.store
            .record(
                account_id,
                &state,
                manual_payouts.is_ok().then_some(true),
                read_at,
            )
            .await?;
        if state.transfers_status == TRANSFERS_CLOSED {
            return Ok(());
        }
        manual_payouts
    }

    pub async fn recheck_accounts(&self) -> Result<usize, Error> {
        let due = self.store.to_recheck(RECHECK_BATCH_SIZE).await?;
        for account_id in &due {
            self.check_account(account_id).await;
        }
        Ok(due.len())
    }

    pub async fn run(&self) {
        if !self.guest_payments.on_for_anyone() {
            return;
        }
        let mut ticker = tokio::time::interval_at(Instant::now() + RECHECK_EVERY, RECHECK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.recheck_accounts().await {
                tracing::error!(%error, "Recheck host Stripe accounts");
            }
        }
    }
}

#[async_trait]
impl EventHandler for Service {
    async fn handle(&self, event: &Event) -> anyhow::Result<()> {
        if is_account_event(&event.kind) {
            self.refresh(&event.object_id).await?;
        }
        Ok(())
    }
}

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use super::{
    AutomaticMessages, BookingUpkeep, Email, EmailAddresses, EmailSender, Error, ReviewPublisher,
    StayCompleter,
};
use crate::accounts::PostgresAccountStore;
use crate::auth::{BoxError, ClerkUsers};
use crate::auto_messages::AutoMessageService;
use crate::bookings::{self, BookingEvent};
use crate::cancellations::{self, CancellationService};
use crate::email::ResendClient;
use crate::reviews::ReviewService;
use crate::stays::{Nudger, StayService};

#[async_trait]
impl StayCompleter for StayService {
    async fn complete_finished(&self) -> Result<i64, BoxError> {
        Ok(StayService::complete_finished(self).await?)
    }
}

#[async_trait]
impl ReviewPublisher for ReviewService {
    async fn publish_due(&self) -> Result<i64, BoxError> {
        Ok(ReviewService::publish_due(self).await?)
    }
}

#[async_trait]
impl AutomaticMessages for AutoMessageService {
    async fn send_due(&self) -> Result<i64, BoxError> {
        Ok(i64::try_from(AutoMessageService::send_due(self).await?)?)
    }
}

#[async_trait]
impl BookingUpkeep for CancellationService {
    async fn expire_requests(&self) -> Result<i64, BoxError> {
        Ok(i64::try_from(
            CancellationService::expire_requests(self).await?,
        )?)
    }
}

#[async_trait]
impl EmailSender for ResendClient {
    async fn send(&self, email: &Email) -> Result<(), BoxError> {
        Ok(ResendClient::send(self, email).await?)
    }
}

pub struct AccountEmails {
    accounts: PostgresAccountStore,
    clerk: Arc<ClerkUsers>,
}

impl AccountEmails {
    pub fn new(accounts: PostgresAccountStore, clerk: Arc<ClerkUsers>) -> Self {
        Self { accounts, clerk }
    }
}

#[async_trait]
impl EmailAddresses for AccountEmails {
    async fn verified_email(&self, account_id: Uuid) -> Result<String, BoxError> {
        let clerk_user_id = self
            .accounts
            .clerk_user_id(account_id)
            .await
            .map_err(|error| Error::context("find sign in identity", error))?;
        Ok(self.clerk.verified_email(&clerk_user_id).await?)
    }
}

pub struct NudgingPublisher<P: ?Sized> {
    publisher: Arc<P>,
    nudger: Arc<dyn Nudger>,
}

impl<P: ?Sized> NudgingPublisher<P> {
    pub fn new(publisher: Arc<P>, nudger: Arc<dyn Nudger>) -> Self {
        Self { publisher, nudger }
    }
}

impl<P: bookings::Publisher + ?Sized> bookings::Publisher for NudgingPublisher<P> {
    fn publish(&self, user_id: Uuid, kind: &str, event: &BookingEvent) {
        self.publisher.publish(user_id, kind, event);
        self.nudger.nudge();
    }
}

impl<P: cancellations::Publisher + ?Sized> cancellations::Publisher for NudgingPublisher<P> {
    fn publish(&self, user_id: Uuid, kind: &str, event: &cancellations::Event) {
        self.publisher.publish(user_id, kind, event);
        self.nudger.nudge();
    }
}

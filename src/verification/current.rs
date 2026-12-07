use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::{Attempt, Error, ReviewState, STATUS_STALE, Status, StatusResponse};

pub const REVERIFY_AFTER: Duration = Duration::from_secs(365 * 24 * 60 * 60);
const REVERIFY_AFTER_DELTA: TimeDelta = TimeDelta::days(365);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompletedVerification {
    pub id: Uuid,
    pub completed_at: DateTime<Utc>,
}

#[async_trait]
pub trait CompletedReader: Send + Sync {
    async fn latest_completed(
        &self,
        account_id: Uuid,
    ) -> Result<Option<CompletedVerification>, Error>;
}

#[async_trait]
pub trait CurrentChecker: Send + Sync {
    async fn current_verification_id(&self, account_id: Uuid) -> Result<Option<Uuid>, Error>;
}

pub struct CurrentVerifier {
    reader: Arc<dyn CompletedReader>,
    now: fn() -> DateTime<Utc>,
}

impl CurrentVerifier {
    pub fn new(reader: Arc<dyn CompletedReader>) -> Self {
        Self::with_clock(reader, Utc::now)
    }

    pub fn with_clock(reader: Arc<dyn CompletedReader>, now: fn() -> DateTime<Utc>) -> Self {
        Self { reader, now }
    }
}

#[async_trait]
impl CurrentChecker for CurrentVerifier {
    async fn current_verification_id(&self, account_id: Uuid) -> Result<Option<Uuid>, Error> {
        let completed = self.reader.latest_completed(account_id).await?;
        Ok(completed
            .filter(|completed| (self.now)() - completed.completed_at <= REVERIFY_AFTER_DELTA)
            .map(|completed| completed.id))
    }
}

pub(super) fn summarize(attempts: &[Attempt], now: DateTime<Utc>) -> StatusResponse {
    let verified = attempts
        .iter()
        .any(|attempt| effective_status(attempt, now) == Status::Completed.as_str());
    let latest = attempts
        .iter()
        .find(|attempt| went_somewhere(attempt))
        .or_else(|| attempts.first());
    StatusResponse {
        status: latest
            .map_or("none", |attempt| effective_status(attempt, now))
            .to_owned(),
        verified,
    }
}

fn went_somewhere(attempt: &Attempt) -> bool {
    attempt.status != Status::Created && attempt.status != Status::Expired
}

fn effective_status(attempt: &Attempt, now: DateTime<Utc>) -> &'static str {
    if attempt.status != Status::Completed {
        attempt.status.as_str()
    } else if attempt.revoked || attempt.review == Some(ReviewState::Rejected) {
        Status::Declined.as_str()
    } else if attempt.review == Some(ReviewState::Pending) {
        Status::NeedsReview.as_str()
    } else if now - attempt.completed_at > REVERIFY_AFTER_DELTA {
        STATUS_STALE
    } else {
        Status::Completed.as_str()
    }
}

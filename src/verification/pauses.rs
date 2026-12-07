use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

use super::{Error, REVERIFY_AFTER};

pub const PAUSE_GRACE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const PAUSE_INTERVAL: Duration = Duration::from_secs(60 * 60);
const PAUSE_TIMEOUT: Duration = Duration::from_secs(2 * 60);

#[async_trait]
pub trait PauseApplier: Send + Sync {
    async fn apply_verification_pauses(
        &self,
        valid_days: i32,
        grace_days: i32,
    ) -> Result<(), Error>;
}

pub struct VerificationPauseService {
    store: Arc<dyn PauseApplier>,
}

fn whole_days(span: Duration) -> i32 {
    (span.as_secs() / (24 * 60 * 60)) as i32
}

impl VerificationPauseService {
    pub fn new(store: Arc<dyn PauseApplier>) -> Self {
        Self { store }
    }

    pub async fn run_once(&self) -> Result<(), Error> {
        tokio::time::timeout(
            PAUSE_TIMEOUT,
            self.store
                .apply_verification_pauses(whole_days(REVERIFY_AFTER), whole_days(PAUSE_GRACE)),
        )
        .await
        .unwrap_or_else(|_| {
            Err(Error::Other(
                "apply verification pauses: context deadline exceeded".to_owned(),
            ))
        })
    }

    async fn run_cycle(&self) {
        if let Err(error) = self.run_once().await {
            tracing::error!(%error, "verification pauses not applied and will retry");
        }
    }

    pub async fn run(&self) {
        self.run_cycle().await;
        let mut ticker = interval_at(Instant::now() + PAUSE_INTERVAL, PAUSE_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            self.run_cycle().await;
        }
    }
}

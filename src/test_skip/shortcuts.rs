use std::sync::Arc;

use sqlx::PgPool;

use super::{
    Error, IdSkipService, PassRecorder, PostgresTimeSkipStore, StayCompleter, TESTERS_VARIABLE,
    Testers, TimeSkipService, enabled,
};

#[derive(Clone)]
pub struct Shortcuts {
    pub time_skip: Arc<TimeSkipService>,
    pub id_skip: Arc<IdSkipService>,
    pub testers: Arc<Testers>,
}

impl Shortcuts {
    pub fn from_lookup(
        lookup: impl Fn(&str) -> String,
        stripe_key: &str,
        pool: PgPool,
        stays: Arc<dyn StayCompleter>,
        passes: Arc<dyn PassRecorder>,
    ) -> Result<Option<Self>, Error> {
        let on = enabled(&lookup, stripe_key)?;
        if on {
            tracing::warn!(
                "test time skip is on: listed testers can move the dates of their own bookings"
            );
        }
        let testers = Testers::from_lookup(&lookup)?;
        if !on {
            return Ok(None);
        }
        tracing::warn!(
            who = %testers.describe(),
            "test shortcuts are limited by {TESTERS_VARIABLE}"
        );
        tracing::warn!(
            "test ID skip is on: listed testers can pass their own ID check without sending an ID"
        );
        Ok(Some(Self {
            time_skip: Arc::new(TimeSkipService::new(
                Arc::new(PostgresTimeSkipStore::new(pool)),
                stays,
            )),
            id_skip: Arc::new(IdSkipService::new(passes)),
            testers: Arc::new(testers),
        }))
    }
}

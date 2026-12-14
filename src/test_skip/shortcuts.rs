use std::sync::Arc;

use sqlx::PgPool;

use super::{
    Error, PostgresTimeSkipStore, StayCompleter, TESTERS_VARIABLE, Testers, TimeSkipService,
    enabled,
};

#[derive(Clone)]
pub struct Shortcuts {
    pub time_skip: Arc<TimeSkipService>,
    pub testers: Arc<Testers>,
}

impl Shortcuts {
    pub fn from_lookup(
        lookup: impl Fn(&str) -> String,
        stripe_key: &str,
        pool: PgPool,
        stays: Arc<dyn StayCompleter>,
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
        Ok(Some(Self {
            time_skip: Arc::new(TimeSkipService::new(
                Arc::new(PostgresTimeSkipStore::new(pool)),
                stays,
            )),
            testers: Arc::new(testers),
        }))
    }
}

use std::sync::Arc;

use chrono::{DateTime, TimeDelta, Utc};
use uuid::Uuid;

use super::{ALL_KINDS, AdminChecker, Error, Event, Kind, Query, Store};

const FEED_LIMIT: i64 = 150;
pub(super) const FEED_LOOKBACK: TimeDelta = TimeDelta::days(30);

pub struct TeamEventsService {
    store: Arc<dyn Store>,
    admins: Arc<dyn AdminChecker>,
    now: fn() -> DateTime<Utc>,
}

impl TeamEventsService {
    pub fn new(store: Arc<dyn Store>, admins: Arc<dyn AdminChecker>) -> Self {
        Self::with_clock(store, admins, Utc::now)
    }

    pub fn with_clock(
        store: Arc<dyn Store>,
        admins: Arc<dyn AdminChecker>,
        now: fn() -> DateTime<Utc>,
    ) -> Self {
        Self { store, admins, now }
    }

    pub async fn feed(
        &self,
        admin_id: Uuid,
        since: Option<DateTime<Utc>>,
        kinds: &[String],
    ) -> Result<Vec<Event>, Error> {
        let admin = self
            .admins
            .is_admin(admin_id)
            .await
            .map_err(Error::CheckAdmin)?;
        if !admin {
            return Err(Error::NotAdmin);
        }
        let kinds = valid_kinds(kinds)?;
        let earliest = (self.now)() - FEED_LOOKBACK;
        let query = Query {
            since: since.map_or(earliest, |since| since.max(earliest)),
            kinds,
            limit: FEED_LIMIT,
        };
        self.store.events(admin_id, &query).await
    }
}

fn valid_kinds(kinds: &[String]) -> Result<Vec<Kind>, Error> {
    if kinds.is_empty() {
        return Ok(ALL_KINDS.to_vec());
    }
    kinds
        .iter()
        .map(|kind| Kind::parse(kind).ok_or_else(|| Error::InvalidKind(kind.clone())))
        .collect()
}

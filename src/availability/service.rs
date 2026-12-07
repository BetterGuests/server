use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::{BookedRange, Error, MAX_BOOKED_RANGES, Reader, Store, WESTERNMOST_OFFSET};

pub struct AvailabilityService {
    store: Arc<dyn Store>,
    pub(super) now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl AvailabilityService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            store,
            now: Arc::new(Utc::now),
        }
    }

    pub async fn booked_ranges(&self, listing_id: Uuid) -> Result<Vec<BookedRange>, Error> {
        let earliest_checkout = (self.now)() + WESTERNMOST_OFFSET;
        self.store
            .booked_ranges(listing_id, earliest_checkout, MAX_BOOKED_RANGES)
            .await
    }
}

#[async_trait]
impl Reader for AvailabilityService {
    async fn booked_ranges(&self, listing_id: Uuid) -> Result<Vec<BookedRange>, Error> {
        AvailabilityService::booked_ranges(self, listing_id).await
    }
}

use async_trait::async_trait;

use super::Service;
use crate::host_payouts::{Event, EventHandler, Feed};

const PAYOUT_EVENTS: &str = "payout.";

#[async_trait]
impl EventHandler for Service {
    async fn handle(&self, event: &Event) -> anyhow::Result<()> {
        if event.feed != Feed::Connected || !event.kind.starts_with(PAYOUT_EVENTS) {
            return Ok(());
        }
        if let Some(booking_id) = self.booking_of(&event.object_id).await? {
            self.settle(booking_id).await?;
        }
        Ok(())
    }
}

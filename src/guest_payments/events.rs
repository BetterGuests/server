use async_trait::async_trait;

use super::Service;
use crate::host_payouts::{Event, EventHandler, Feed};

const HANDLED: [&str; 6] = [
    "checkout.session.completed",
    "checkout.session.expired",
    "payment_intent.amount_capturable_updated",
    "payment_intent.succeeded",
    "payment_intent.canceled",
    "payment_intent.payment_failed",
];

#[async_trait]
impl EventHandler for Service {
    async fn handle(&self, event: &Event) -> anyhow::Result<()> {
        if event.feed != Feed::Platform || !HANDLED.contains(&event.kind.as_str()) {
            return Ok(());
        }
        if let Some(booking_id) = self.booking_in(&event.kind, &event.object_id).await? {
            self.settle(booking_id, false).await?;
        }
        Ok(())
    }
}

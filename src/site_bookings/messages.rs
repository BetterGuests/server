use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tokio::time::MissedTickBehavior;
use uuid::Uuid;

use super::service::trying_again_soon_is_no_use;
use super::{Error, PostedMessage, PostgresStore};
use crate::contact_info;
use crate::guest_mail;
use crate::messages::{
    Event, MAX_BODY_RUNES, MESSAGE_EVENT_KIND, Message, MessageEvent, Publisher, Role,
};
use crate::third_party_integrations::pms::{HospitableBookings, SiteMessage};

const LOOK_FOR_WORK_EVERY: Duration = Duration::from_secs(60);
pub(super) const LEFT_OUT: &str = "[Contact details removed]";

pub struct MessageCopier {
    store: Arc<PostgresStore>,
    hospitable: HospitableBookings,
    publisher: Arc<dyn Publisher>,
}

pub(crate) fn without_contact_details(body: &str) -> String {
    if !contact_info::found(body) {
        return body.chars().take(MAX_BODY_RUNES).collect();
    }
    let mut kept: Vec<&str> = Vec::new();
    for line in body.lines() {
        if !contact_info::found(line) {
            kept.push(line);
        } else if kept.last() != Some(&LEFT_OUT) {
            kept.push(LEFT_OUT);
        }
    }
    let kept = kept.join("\n");
    if contact_info::found(&kept) {
        return LEFT_OUT.to_owned();
    }
    kept.chars().take(MAX_BODY_RUNES).collect()
}

pub(crate) fn announce(
    publisher: &dyn Publisher,
    posted: PostedMessage,
    message_id: Uuid,
    from_host: bool,
    automatic: bool,
    body: String,
) {
    let event = Event::Message(Box::new(MessageEvent {
        conversation_id: posted.conversation_id,
        message: Message {
            id: message_id,
            conversation_id: posted.conversation_id,
            sender_role: if from_host { Role::Host } else { Role::Guest },
            body,
            created_at: posted.created_at,
            automatic,
            ..Message::default()
        },
    }));
    for account in [posted.guest_id, posted.host_id] {
        publisher.publish(account, MESSAGE_EVENT_KIND, &event);
    }
}

fn fingerprint(message: &SiteMessage) -> Vec<u8> {
    let mut hash = Sha256::new();
    hash.update(message.sent_at.timestamp_micros().to_be_bytes());
    hash.update([u8::from(message.from_host)]);
    hash.update(message.body.as_bytes());
    hash.finalize().to_vec()
}

impl MessageCopier {
    pub fn new(
        store: Arc<PostgresStore>,
        hospitable: HospitableBookings,
        publisher: Arc<dyn Publisher>,
    ) -> Self {
        Self {
            store,
            hospitable,
            publisher,
        }
    }

    pub async fn run(&self) {
        let mut ticker = tokio::time::interval(LOOK_FOR_WORK_EVERY);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            if let Err(error) = self.sweep().await {
                tracing::error!(%error, "Copy messages from host sites");
            }
        }
    }

    pub async fn sweep(&self) -> Result<(), Error> {
        while let Some((id, host_id, reservation_id)) = self.store.claim_messages().await? {
            match self.copy(id, host_id, &reservation_id).await {
                Ok(()) => {}
                Err(error @ Error::Database { .. }) => return Err(error),
                Err(error) => {
                    tracing::error!(site_booking_id = %id, %error, "Copy messages from a host's site");
                    if trying_again_soon_is_no_use(&error) {
                        self.store.pause_messages(id).await?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn copy(&self, id: Uuid, host_id: Uuid, reservation_id: &str) -> Result<(), Error> {
        for there in self.hospitable.messages(host_id, reservation_id).await? {
            let body = without_contact_details(&there.body);
            let message_id = Uuid::new_v4();
            let posted = self
                .store
                .post_message(
                    id,
                    &fingerprint(&there),
                    &guest_mail::key(&there.body),
                    &there,
                    &body,
                    message_id,
                )
                .await?;
            let Some(posted) = posted else {
                continue;
            };
            announce(
                self.publisher.as_ref(),
                posted,
                message_id,
                there.from_host,
                there.automatic,
                body,
            );
        }
        Ok(())
    }
}

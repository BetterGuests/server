use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Deserialize;

use super::signature::Signature;
use super::{Error, PostgresStore};
use crate::web;

const HANDLING_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Feed {
    Platform,
    Connected,
    Accounts,
}

impl Feed {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Platform => "platform",
            Self::Connected => "connected",
            Self::Accounts => "accounts",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Event {
    pub id: String,
    pub kind: String,
    pub feed: Feed,
    pub object_id: String,
}

#[derive(Deserialize)]
struct Payload {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    livemode: bool,
    #[serde(default)]
    related_object: Option<Subject>,
    #[serde(default)]
    data: Option<Snapshot>,
}

#[derive(Deserialize)]
struct Snapshot {
    #[serde(default)]
    object: Option<Subject>,
}

#[derive(Default, Deserialize)]
struct Subject {
    #[serde(default, deserialize_with = "web::null_as_default")]
    id: String,
}

impl Payload {
    fn into_event(self, feed: Feed) -> Event {
        let subject = self
            .related_object
            .or_else(|| self.data.and_then(|data| data.object))
            .unwrap_or_default();
        Event {
            id: self.id,
            kind: self.kind,
            feed,
            object_id: subject.id,
        }
    }
}

#[async_trait]
pub trait EventHandler: Send + Sync {
    async fn handle(&self, event: &Event) -> anyhow::Result<()>;
}

#[derive(Debug, thiserror::Error)]
pub(super) enum Refusal {
    #[error("the signature is missing, too old or wrong")]
    Signature,
    #[error("the event could not be read: {0}")]
    Unreadable(serde_json::Error),
    #[error("save the event: {0}")]
    NotSaved(Error),
    #[error("handle event {id} ({kind}): {cause:#}")]
    NotHandled {
        id: String,
        kind: String,
        cause: anyhow::Error,
    },
}

pub struct EventReceiver {
    store: PostgresStore,
    secrets: Vec<(Feed, String)>,
    live: bool,
    handlers: Vec<Arc<dyn EventHandler>>,
}

impl EventReceiver {
    pub fn new(store: PostgresStore, secrets: Vec<(Feed, String)>, live: bool) -> Self {
        Self {
            store,
            secrets,
            live,
            handlers: Vec::new(),
        }
    }

    pub fn with_handler(mut self, handler: Arc<dyn EventHandler>) -> Self {
        self.handlers.push(handler);
        self
    }

    fn feed_of(&self, header: &str, body: &[u8], now: DateTime<Utc>) -> Option<Feed> {
        let signature = Signature::parse(header).filter(|signature| signature.is_recent(now))?;
        self.secrets
            .iter()
            .find(|(_, secret)| signature.matches(secret, body))
            .map(|(feed, _)| *feed)
    }

    pub(super) async fn receive(
        &self,
        header: &str,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> Result<(), Refusal> {
        let feed = self.feed_of(header, body, now).ok_or(Refusal::Signature)?;
        let payload: Payload = serde_json::from_slice(body).map_err(Refusal::Unreadable)?;
        if payload.livemode != self.live {
            return Ok(());
        }
        let event = payload.into_event(feed);
        if !self
            .store
            .begin_event(&event)
            .await
            .map_err(Refusal::NotSaved)?
        {
            return Ok(());
        }
        tokio::time::timeout(HANDLING_TIMEOUT, self.handle(&event))
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("took too long")))
            .map_err(|cause| Refusal::NotHandled {
                id: event.id.clone(),
                kind: event.kind.clone(),
                cause,
            })
    }

    async fn handle(&self, event: &Event) -> anyhow::Result<()> {
        for handler in &self.handlers {
            handler.handle(event).await?;
        }
        Ok(self.store.finish_event(&event.id).await?)
    }
}

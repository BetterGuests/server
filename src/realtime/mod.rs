mod http;
mod origin;
mod service;

use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use crate::auth::{AuthService, BoxError};

pub use http::{RealtimeHandler, connect};
pub use service::{Connection, RealtimeService, Subscription};

pub const FRAME_AUTH: &str = "auth";
pub const FRAME_READY: &str = "ready";
pub const FRAME_FOCUS: &str = "focus";

const MAX_INBOUND_FRAME_BYTES: usize = 24 << 10;
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(5);
const INBOUND_WINDOW: Duration = Duration::from_secs(5);
const MAX_INBOUND_PER_WINDOW: usize = 60;
const OUTBOUND_BUFFER: usize = 32;
const MAX_CONNECTIONS_PER_USER: usize = 8;
const MAX_TOPIC_BYTES: usize = 120;
const FOCUS_NOTICE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("too many open connections for this account")]
    TooManyConnections,
}

#[async_trait]
pub trait FocusListener: Send + Sync {
    async fn focus_changed(&self, user_id: Uuid, topic: &str, present: bool);
}

#[async_trait]
pub trait Receiver: Send + Sync {
    async fn receive(&self, user_id: Uuid, data: &str) -> Result<(), BoxError>;
}

#[async_trait]
pub trait Authenticator: Send + Sync {
    async fn authenticate(&self, authorization: &str) -> Result<Uuid, BoxError>;
}

#[async_trait]
impl Authenticator for AuthService {
    async fn authenticate(&self, authorization: &str) -> Result<Uuid, BoxError> {
        Ok(AuthService::authenticate(self, authorization).await?)
    }
}

#[cfg(test)]
mod tests;

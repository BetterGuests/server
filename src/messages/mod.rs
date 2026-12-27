mod http;
mod images;
mod service;
mod store;

use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::auth::BoxError;
use crate::realtime::RealtimeService;
use crate::web;

pub(crate) use http::query_values;
pub use http::{
    MessageApi, TypingReceiver, delete_conversation, delete_message, get_conversation,
    list_conversations, list_messages, mark_read, open_conversation, pin_conversation,
    react_to_message, request_image_upload, send_message, typing,
};
pub use images::{ChatImages, ImageUpload};
pub use service::{MessageService, conversation_topic};
pub use store::PostgresMessageStore;

pub const MESSAGE_EVENT_KIND: &str = "message";
pub const MESSAGE_DELETED_EVENT_KIND: &str = "message_deleted";
pub const REACTIONS_EVENT_KIND: &str = "reactions";
pub const TYPING_EVENT_KIND: &str = "typing";
pub const PRESENCE_EVENT_KIND: &str = "presence";

pub const MAX_BODY_RUNES: usize = 4000;
const PREVIEW_RUNES: usize = 200;
const DEFAULT_PAGE_SIZE: i64 = 50;
const MAX_PAGE_SIZE: i64 = 100;
const MAX_LISTED_THREADS: i64 = 100;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    #[default]
    Guest,
    Host,
    System,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Message {
    pub id: Uuid,
    pub conversation_id: Uuid,
    #[serde(skip)]
    pub sender_id: Uuid,
    pub sender_role: Role,
    pub body: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub booking_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<Reply>,
    pub reactions: Vec<Reaction>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub automatic: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub private: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub details: String,
    #[serde(skip)]
    pub image_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub image_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub sticker: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Reply {
    pub id: Uuid,
    pub sender_role: Role,
    pub body: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Reaction {
    pub emoji: String,
    pub role: Role,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub id: Uuid,
    pub body: String,
    pub reply_to_id: Uuid,
    pub image_key: String,
    pub sticker: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Participants {
    pub guest_id: Uuid,
    pub host_id: Uuid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub role: Role,
    pub counterparty_id: Uuid,
    pub counterparty_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub counterparty_avatar_url: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub last_message_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_message_preview: String,
    pub unread_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub counterparty_reply_minutes: Option<i32>,
    pub can_delete: bool,
    pub pinned: bool,
    pub stay_ended: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stay: Option<Stay>,
    pub damage_reportable: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub booking_email_changed: bool,
    #[serde(skip)]
    pub participants: Participants,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Stay {
    pub booking_id: Uuid,
    pub starts_on: String,
    pub ends_on: String,
    pub status: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OpenTarget {
    pub booking_id: Uuid,
    pub listing_id: Uuid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MessagePage {
    pub messages: Vec<Message>,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageEvent {
    pub conversation_id: Uuid,
    pub message: Message,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MessageDeletedEvent {
    pub conversation_id: Uuid,
    pub message_id: Uuid,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReactionsEvent {
    pub conversation_id: Uuid,
    pub message_id: Uuid,
    pub reactions: Vec<Reaction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TypingEvent {
    pub conversation_id: Uuid,
    pub role: Role,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub draft: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub idle: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PresenceEvent {
    pub conversation_id: Uuid,
    pub role: Role,
    pub here: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Event {
    Message(Box<MessageEvent>),
    MessageDeleted(MessageDeletedEvent),
    Reactions(ReactionsEvent),
    Typing(TypingEvent),
    Presence(PresenceEvent),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypingUpdate {
    pub draft: String,
    pub idle: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("conversation not found")]
    ConversationNotFound,
    #[error("invalid conversation: {0}")]
    InvalidConversation(String),
    #[error("invalid message: {0}")]
    InvalidMessage(String),
    #[error("message not found")]
    MessageNotFound,
    #[error("invalid reaction: {0}")]
    InvalidReaction(String),
    #[error("stay still open")]
    StayStillOpen,
    #[error("photo refused: {0}")]
    ImageRefused(String),
    #[error("photos are turned off")]
    ImagesOff,
    #[error("chat photo storage: {0}")]
    ImageStorage(BoxError),
    #[error("contact details are not allowed")]
    ContactDetails,
    #[error("open private messages: {0}")]
    PrivateBodies(BoxError),
    #[error("{context}: {source}")]
    Database {
        context: &'static str,
        source: sqlx::Error,
    },
}

impl From<sqlx::Error> for Error {
    fn from(source: sqlx::Error) -> Self {
        Self::Database {
            context: "message storage",
            source,
        }
    }
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn open(
        &self,
        actor_id: Uuid,
        new_id: Uuid,
        target: OpenTarget,
        now: DateTime<Utc>,
    ) -> Result<Uuid, Error>;
    async fn get(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<Summary, Error>;
    async fn list(&self, actor_id: Uuid) -> Result<Vec<Summary>, Error>;
    async fn messages(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        before: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<Vec<Message>, Error>;
    async fn insert(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        draft: &Draft,
        now: DateTime<Utc>,
    ) -> Result<(Message, Participants, bool), Error>;
    async fn delete(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
    ) -> Result<(Participants, String), Error>;
    #[allow(clippy::too_many_arguments)]
    async fn toggle_reaction(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
        reaction_id: Uuid,
        emoji: &str,
        now: DateTime<Utc>,
    ) -> Result<(Vec<Reaction>, Participants), Error>;
    async fn participants(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<Participants, Error>;
    async fn mark_read(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn hide(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn set_pinned(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        pinned: bool,
        now: DateTime<Utc>,
    ) -> Result<(), Error>;
}

pub trait Publisher: Send + Sync {
    fn publish(&self, user_id: Uuid, kind: &str, event: &Event);
}

pub trait FocusTracker: Send + Sync {
    fn publish_focused(&self, user_id: Uuid, topic: &str, kind: &str, event: &Event);
    fn focused(&self, user_id: Uuid, topic: &str) -> bool;
}

impl Publisher for RealtimeService {
    fn publish(&self, user_id: Uuid, kind: &str, event: &Event) {
        RealtimeService::publish(self, user_id, kind, event);
    }
}

impl FocusTracker for RealtimeService {
    fn publish_focused(&self, user_id: Uuid, topic: &str, kind: &str, event: &Event) {
        RealtimeService::publish_focused(self, user_id, topic, kind, event);
    }

    fn focused(&self, user_id: Uuid, topic: &str) -> bool {
        RealtimeService::focused(self, user_id, topic)
    }
}

#[async_trait]
pub trait PrivateBodies: Send + Sync {
    async fn unseal(
        &self,
        viewer_id: Uuid,
        message_ids: &[Uuid],
    ) -> Result<HashMap<Uuid, String>, BoxError>;
}

#[async_trait]
pub trait Inbox: Send + Sync {
    async fn list(&self, actor_id: Uuid) -> Result<Vec<Summary>, Error>;
    async fn get(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<Summary, Error>;
    async fn messages(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        before: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<MessagePage, Error>;
    async fn mark_read(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<(), Error>;
    async fn hide(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<(), Error>;
    async fn set_pinned(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        pinned: bool,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait Opener: Send + Sync {
    async fn open(&self, actor_id: Uuid, target: OpenTarget) -> Result<Summary, Error>;
}

#[async_trait]
pub trait Typist: Send + Sync {
    async fn typing(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        update: TypingUpdate,
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait Sender: Typist {
    async fn image_upload(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<ImageUpload, Error>;
    async fn send(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        draft: Draft,
    ) -> Result<Message, Error>;
    async fn delete(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
    ) -> Result<(), Error>;
    async fn react(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
        emoji: &str,
    ) -> Result<Vec<Reaction>, Error>;
}

#[cfg(test)]
mod tests;

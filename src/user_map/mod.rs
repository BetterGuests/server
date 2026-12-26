mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::Serialize;
use uuid::Uuid;

use crate::auth::BoxError;
use crate::web;

pub use http::summary;
pub use service::UserMapService;
pub use store::ClerkDirectory;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Member {
    pub clerk_user_id: String,
    pub original_clerk_user_id: String,
    pub name: String,
    pub image_url: String,
    pub joined_at: DateTime<Utc>,
    pub last_active_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub city: String,
    pub country: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignIn {
    pub at: DateTime<Utc>,
    pub last_active_at: DateTime<Utc>,
    pub place: Place,
    pub device: String,
    pub browser: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemberActivity {
    pub place: Place,
    pub sign_ins: Vec<SignIn>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Summary {
    pub total: i64,
    pub active_7d: i64,
    pub joined_30d: i64,
    pub unplaced: i64,
    pub truncated: bool,
    pub members: Vec<MemberView>,
    pub events: Vec<EventView>,
    pub days: Vec<DayView>,
    #[serde(serialize_with = "web::rfc3339")]
    pub read_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MemberView {
    pub id: String,
    pub account_id: String,
    pub name: String,
    pub image_url: String,
    pub city: String,
    pub country: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub joined_at: DateTime<Utc>,
    #[serde(serialize_with = "web::rfc3339_option")]
    pub last_active_at: Option<DateTime<Utc>>,
    pub sign_ins_30d: i64,
    pub has_history: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    SignedIn,
    Joined,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EventView {
    pub kind: EventKind,
    #[serde(serialize_with = "web::rfc3339")]
    pub at: DateTime<Utc>,
    pub member_id: String,
    pub name: String,
    pub city: String,
    pub country: String,
    pub device: String,
    pub browser: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DayView {
    pub date: String,
    pub active: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotAdmin,
    #[error("check admin: {0}")]
    CheckAdmin(BoxError),
    #[error("list members: {0}")]
    ListMembers(BoxError),
    #[error("member activity: {0}")]
    MemberActivity(BoxError),
}

#[async_trait]
pub trait Directory: Send + Sync {
    async fn members(&self, limit: usize) -> Result<(Vec<Member>, i64), BoxError>;
    async fn activity(&self, clerk_user_id: &str) -> Result<MemberActivity, BoxError>;
}

#[async_trait]
pub trait AdminChecker: Send + Sync {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError>;
}

#[async_trait]
pub trait Reader: Send + Sync {
    async fn summary(&self, admin_id: Uuid) -> Result<Summary, Error>;
}

#[cfg(test)]
mod tests;

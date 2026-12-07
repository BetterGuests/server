mod http;
mod public;
mod service;
mod store;

use std::time::Duration;

use async_trait::async_trait;
use serde::Serialize;
use uuid::Uuid;

pub use crate::guest_tier::VerificationChecker;
pub use http::{
    ProfileHandlers, get_banner, get_own_profile, get_public_profile, remove_banner,
    request_upload, save_banner,
};
pub use public::{
    PublicProfile, PublicProfileService, PublicReader, PublicReview, PublicReviews, PublicStore,
};
pub use service::ProfileService;
pub use store::PostgresProfileStore;

const MAX_BANNER_BYTES: i64 = 5 << 20;
const UPLOAD_URL_LIFETIME: Duration = Duration::from_secs(10 * 60);
const VIEW_URL_LIFETIME: Duration = Duration::from_secs(60 * 60);
const BANNER_KEY_ROOT: &str = "banners/";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectInfo {
    pub size: i64,
    pub content_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct UploadTicket {
    pub upload_url: String,
    pub banner_key: String,
    pub content_type: String,
    #[serde(rename = "expires_in_seconds")]
    pub expires_in: u64,
    pub max_bytes: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Banner {
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("uploads are not available")]
    UploadsDisabled,
    #[error("banner must be a JPEG, PNG or WebP image under 5 MB")]
    BannerRejected,
    #[error("invalid banner key")]
    InvalidBannerKey,
    #[error("banner was not uploaded")]
    BannerNotUploaded,
    #[error("profile not found")]
    ProfileNotFound,
    #[error("{0}: {1}")]
    Objects(&'static str, #[source] anyhow::Error),
    #[error("check profile verification: {0}")]
    Verification(#[source] anyhow::Error),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> anyhow::Result<String>;
    async fn presign_download(&self, key: &str, expires: Duration) -> anyhow::Result<String>;
    async fn stat(&self, key: &str) -> anyhow::Result<ObjectInfo>;
    async fn remove(&self, key: &str) -> anyhow::Result<()>;
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn banner_key(&self, user_id: Uuid) -> Result<String, Error>;
    async fn set_banner_key(&self, user_id: Uuid, key: &str) -> Result<(), Error>;
}

#[async_trait]
pub trait BannerManager: Send + Sync {
    async fn banner(&self, user_id: Uuid) -> Result<Banner, Error>;
    async fn request_banner_upload(
        &self,
        user_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<UploadTicket, Error>;
    async fn save_banner(&self, user_id: Uuid, key: &str) -> Result<Banner, Error>;
    async fn remove_banner(&self, user_id: Uuid) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;

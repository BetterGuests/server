mod http;
mod service;
mod store;

use async_trait::async_trait;
use serde::Serialize;
use uuid::Uuid;

use crate::auth::BoxError;
use crate::listings::PhotoRefusal;

pub use crate::user_map::AdminChecker;
pub use http::{decide_photo, list_photos};
pub use service::PhotoReviewService;
pub use store::PostgresPhotoReviewStore;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WaitingPhoto {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub listing_title: String,
    pub city: String,
    pub own: bool,
    #[serde(skip)]
    pub object_key: String,
    pub url: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("not found")]
    NotFound,
    #[error("choose approve, or refuse with a reason")]
    InvalidDecision,
    #[error("check admin: {0}")]
    CheckAdmin(BoxError),
    #[error("sign photo: {0}")]
    SignPhoto(BoxError),
    #[error("{0}: {1}")]
    Database(&'static str, #[source] sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn waiting(&self, admin_id: Uuid) -> Result<Vec<WaitingPhoto>, Error>;
    async fn decide(
        &self,
        admin_id: Uuid,
        photo_id: Uuid,
        refusal: Option<&PhotoRefusal>,
    ) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;

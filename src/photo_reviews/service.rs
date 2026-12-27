use std::sync::Arc;
use std::time::Duration;

use uuid::Uuid;

use super::{AdminChecker, Error, Store, WaitingPhoto};
use crate::listings::{PhotoRefusal, PhotoSigner};

const PHOTO_URL_LIFETIME: Duration = Duration::from_secs(60 * 60);
const APPROVE: &str = "approve";
const REFUSE: &str = "refuse";
const REASONS: [(&str, PhotoRefusal); 6] = [
    ("unrelated", PhotoRefusal::UNRELATED),
    ("contact_details", PhotoRefusal::CONTACT_DETAILS),
    ("personal_information", PhotoRefusal::PERSONAL_INFORMATION),
    ("explicit", PhotoRefusal::EXPLICIT),
    ("violent", PhotoRefusal::VIOLENT),
    ("hateful", PhotoRefusal::HATEFUL),
];

pub struct PhotoReviewService {
    store: Arc<dyn Store>,
    admins: Arc<dyn AdminChecker>,
    photos: Arc<dyn PhotoSigner>,
}

impl PhotoReviewService {
    pub fn new(
        store: Arc<dyn Store>,
        admins: Arc<dyn AdminChecker>,
        photos: Arc<dyn PhotoSigner>,
    ) -> Self {
        Self {
            store,
            admins,
            photos,
        }
    }

    pub async fn waiting(&self, admin_id: Uuid) -> Result<Vec<WaitingPhoto>, Error> {
        self.require_admin(admin_id).await?;
        let mut waiting = self.store.waiting(admin_id).await?;
        for photo in &mut waiting {
            photo.url = self
                .photos
                .presign_download(&photo.object_key, PHOTO_URL_LIFETIME)
                .await
                .map_err(Error::SignPhoto)?;
        }
        Ok(waiting)
    }

    pub async fn decide(
        &self,
        admin_id: Uuid,
        photo_id: Uuid,
        action: &str,
        reason: &str,
    ) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let refusal = match action {
            APPROVE => None,
            REFUSE => Some(
                REASONS
                    .into_iter()
                    .find(|(name, _)| *name == reason)
                    .map(|(_, refusal)| refusal)
                    .ok_or(Error::InvalidDecision)?,
            ),
            _ => return Err(Error::InvalidDecision),
        };
        self.store
            .decide(admin_id, photo_id, refusal.as_ref())
            .await?;
        tracing::info!(%photo_id, %admin_id, action, reason, "Listing photo reviewed");
        Ok(())
    }

    async fn require_admin(&self, account_id: Uuid) -> Result<(), Error> {
        let admin = self
            .admins
            .is_admin(account_id)
            .await
            .map_err(Error::CheckAdmin)?;
        admin.then_some(()).ok_or(Error::NotFound)
    }
}

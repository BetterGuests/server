use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use uuid::Uuid;

use super::Error;
use crate::listings::{PhotoRefusal, PhotoScreener, PhotoVerdict};
use crate::object_store;
use crate::photo_clean;

const UPLOAD_LIFETIME: Duration = Duration::from_secs(10 * 60);
const DOWNLOAD_LIFETIME: Duration = Duration::from_secs(60 * 60);
pub(super) const MAX_IMAGE_BYTES: i64 = 7 * 1024 * 1024;
const UPLOAD_SUFFIX: &str = ".upload";
const CHECKED_SUFFIX: &str = ".checked";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageUpload {
    pub upload_url: String,
    pub image_key: String,
}

#[derive(Clone)]
pub struct ChatImages {
    objects: Arc<dyn object_store::Store>,
    screener: Arc<dyn PhotoScreener>,
}

fn prefix(conversation_id: Uuid, sender_id: Uuid) -> String {
    format!("messages/{conversation_id}/{sender_id}/")
}

fn content_type_of(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(b"\xff\xd8\xff") {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"RIFF") && data.get(8..14) == Some(b"WEBPVP".as_slice()) {
        Some("image/webp")
    } else {
        None
    }
}

fn refusal_of(verdict: PhotoVerdict, from_host: bool) -> Option<PhotoRefusal> {
    match verdict {
        PhotoVerdict::Passed => None,
        PhotoVerdict::Unsure(suspected) => {
            (suspected == PhotoRefusal::EXPLICIT).then_some(PhotoRefusal::UNSAFE)
        }
        PhotoVerdict::Refused(refusal) => Some(refusal).filter(|refusal| {
            *refusal != PhotoRefusal::UNRELATED
                && (from_host || *refusal != PhotoRefusal::CONTACT_DETAILS)
        }),
    }
}

fn not_a_photo() -> Error {
    Error::ImageRefused(PhotoRefusal::NOT_A_PHOTO.to_string())
}

impl ChatImages {
    pub fn new(objects: Arc<dyn object_store::Store>, screener: Arc<dyn PhotoScreener>) -> Self {
        Self { objects, screener }
    }

    pub(super) async fn upload(
        &self,
        conversation_id: Uuid,
        sender_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<ImageUpload, Error> {
        if !matches!(content_type, "image/jpeg" | "image/png" | "image/webp") {
            return Err(not_a_photo());
        }
        if !(1..=MAX_IMAGE_BYTES).contains(&size_bytes) {
            return Err(Error::InvalidMessage(
                "a photo must be 7 MB or smaller".to_owned(),
            ));
        }
        let image_key = format!(
            "{}{}{UPLOAD_SUFFIX}",
            prefix(conversation_id, sender_id),
            Uuid::new_v4()
        );
        let upload_url = self
            .objects
            .presign_upload(&image_key, content_type, size_bytes, UPLOAD_LIFETIME)
            .await
            .map_err(|error| Error::ImageStorage(Box::new(error)))?;
        Ok(ImageUpload {
            upload_url,
            image_key,
        })
    }

    pub(super) async fn check(
        &self,
        conversation_id: Uuid,
        sender_id: Uuid,
        upload_key: &str,
        from_host: bool,
    ) -> Result<String, Error> {
        let name = upload_key
            .strip_prefix(&prefix(conversation_id, sender_id))
            .and_then(|name| name.strip_suffix(UPLOAD_SUFFIX))
            .filter(|name| Uuid::parse_str(name).is_ok())
            .ok_or_else(|| Error::InvalidMessage("that photo upload is not yours".to_owned()))?;
        let checked_key = format!(
            "{}{name}{CHECKED_SUFFIX}",
            prefix(conversation_id, sender_id)
        );
        if self.objects.stat(&checked_key).await.is_ok() {
            return Ok(checked_key);
        }
        let data = self
            .objects
            .read(upload_key, MAX_IMAGE_BYTES.unsigned_abs())
            .await
            .map_err(|error| Error::ImageStorage(Box::new(error)))?;
        let content_type = content_type_of(&data).ok_or_else(not_a_photo)?;
        let data = tokio::task::spawn_blocking(move || photo_clean::clean(&data))
            .await
            .map_err(|error| Error::ImageStorage(Box::new(error)))?
            .map_err(|_| not_a_photo())?;
        let verdict = self
            .screener
            .screen(&data, content_type)
            .await
            .map_err(Error::ImageStorage)?;
        if let Some(refusal) = refusal_of(verdict, from_host) {
            self.discard(upload_key).await;
            return Err(Error::ImageRefused(refusal.to_string()));
        }
        self.objects
            .write(&checked_key, content_type, data)
            .await
            .map_err(|error| Error::ImageStorage(Box::new(error)))?;
        self.discard(upload_key).await;
        Ok(checked_key)
    }

    pub(super) async fn url(&self, key: &str) -> Result<String, Error> {
        self.objects
            .presign_download(key, DOWNLOAD_LIFETIME)
            .await
            .map_err(|error| Error::ImageStorage(Box::new(error)))
    }

    pub(super) async fn discard(&self, key: &str) {
        if let Err(error) = self.objects.remove(key).await {
            tracing::error!(%error, "remove chat photo");
        }
    }
}

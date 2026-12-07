use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use super::{
    BANNER_KEY_ROOT, Banner, BannerManager, Error, MAX_BANNER_BYTES, ObjectStore, Store,
    UPLOAD_URL_LIFETIME, UploadTicket, VIEW_URL_LIFETIME,
};

pub struct ProfileService {
    store: Arc<dyn Store>,
    objects: Option<Arc<dyn ObjectStore>>,
}

fn banner_extension(content_type: &str) -> Option<&'static str> {
    match content_type {
        "image/jpeg" => Some(".jpg"),
        "image/png" => Some(".png"),
        "image/webp" => Some(".webp"),
        _ => None,
    }
}

pub(super) fn banner_key_prefix(user_id: Uuid) -> String {
    format!("{BANNER_KEY_ROOT}{user_id}/")
}

fn valid_banner_key(key: &str, user_id: Uuid) -> bool {
    key.strip_prefix(&banner_key_prefix(user_id))
        .is_some_and(|rest| !rest.is_empty() && !rest.contains('/') && !rest.contains(".."))
}

impl ProfileService {
    pub fn new(store: Arc<dyn Store>, objects: Option<Arc<dyn ObjectStore>>) -> Self {
        Self { store, objects }
    }

    fn objects(&self) -> Result<&dyn ObjectStore, Error> {
        self.objects.as_deref().ok_or(Error::UploadsDisabled)
    }

    pub async fn request_banner_upload(
        &self,
        user_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<UploadTicket, Error> {
        let objects = self.objects()?;
        let extension = banner_extension(content_type)
            .filter(|_| size_bytes > 0 && size_bytes <= MAX_BANNER_BYTES)
            .ok_or(Error::BannerRejected)?;
        let key = format!(
            "{}{}{extension}",
            banner_key_prefix(user_id),
            Uuid::new_v4()
        );
        let upload_url = objects
            .presign_upload(&key, content_type, size_bytes, UPLOAD_URL_LIFETIME)
            .await
            .map_err(|error| Error::Objects("presign banner upload", error))?;
        Ok(UploadTicket {
            upload_url,
            banner_key: key,
            content_type: content_type.to_owned(),
            expires_in: UPLOAD_URL_LIFETIME.as_secs(),
            max_bytes: MAX_BANNER_BYTES,
        })
    }

    pub async fn save_banner(&self, user_id: Uuid, key: &str) -> Result<Banner, Error> {
        let objects = self.objects()?;
        if !valid_banner_key(key, user_id) {
            return Err(Error::InvalidBannerKey);
        }
        let info = objects
            .stat(key)
            .await
            .map_err(|_| Error::BannerNotUploaded)?;
        if banner_extension(&info.content_type).is_none()
            || info.size <= 0
            || info.size > MAX_BANNER_BYTES
        {
            discard(objects, key).await;
            return Err(Error::BannerRejected);
        }
        let previous = self.store.banner_key(user_id).await?;
        self.store.set_banner_key(user_id, key).await?;
        if !previous.is_empty() && previous != key {
            discard(objects, &previous).await;
        }
        signed(objects, key).await
    }

    pub async fn banner(&self, user_id: Uuid) -> Result<Banner, Error> {
        let Some(objects) = self.objects.as_deref() else {
            return Ok(Banner::default());
        };
        let key = self.store.banner_key(user_id).await?;
        if key.is_empty() {
            return Ok(Banner::default());
        }
        signed(objects, &key).await
    }

    pub async fn remove_banner(&self, user_id: Uuid) -> Result<(), Error> {
        let previous = self.store.banner_key(user_id).await?;
        if previous.is_empty() {
            return Ok(());
        }
        self.store.set_banner_key(user_id, "").await?;
        if let Some(objects) = self.objects.as_deref() {
            discard(objects, &previous).await;
        }
        Ok(())
    }
}

async fn signed(objects: &dyn ObjectStore, key: &str) -> Result<Banner, Error> {
    let url = objects
        .presign_download(key, VIEW_URL_LIFETIME)
        .await
        .map_err(|error| Error::Objects("presign banner download", error))?;
    Ok(Banner { url })
}

async fn discard(objects: &dyn ObjectStore, key: &str) {
    if let Err(error) = objects.remove(key).await {
        tracing::warn!(%error, "Remove banner object");
    }
}

#[async_trait]
impl BannerManager for ProfileService {
    async fn banner(&self, user_id: Uuid) -> Result<Banner, Error> {
        ProfileService::banner(self, user_id).await
    }

    async fn request_banner_upload(
        &self,
        user_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<UploadTicket, Error> {
        ProfileService::request_banner_upload(self, user_id, content_type, size_bytes).await
    }

    async fn save_banner(&self, user_id: Uuid, key: &str) -> Result<Banner, Error> {
        ProfileService::save_banner(self, user_id, key).await
    }

    async fn remove_banner(&self, user_id: Uuid) -> Result<(), Error> {
        ProfileService::remove_banner(self, user_id).await
    }
}

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::{
    BoxError, ObjectInfo, PhotoFileReader, PhotoFileWriter, PhotoObjects, PhotoSigner,
    ReusedPhotoSigner,
};
use crate::object_store::Store;

struct CacheableDownloads(Arc<dyn Store>);

#[async_trait]
impl PhotoSigner for CacheableDownloads {
    async fn presign_download(&self, key: &str, expires: Duration) -> Result<String, BoxError> {
        Ok(self.0.presign_cacheable_download(key, expires).await?)
    }
}

pub struct StoredPhotoObjects {
    store: Arc<dyn Store>,
    downloads: ReusedPhotoSigner,
}

impl StoredPhotoObjects {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self {
            downloads: ReusedPhotoSigner::new(Arc::new(CacheableDownloads(store.clone()))),
            store,
        }
    }
}

pub fn listing_objects_from(store: Arc<dyn Store>) -> Arc<dyn PhotoObjects> {
    Arc::new(StoredPhotoObjects::new(store))
}

#[async_trait]
impl PhotoSigner for StoredPhotoObjects {
    async fn presign_download(&self, key: &str, expires: Duration) -> Result<String, BoxError> {
        self.downloads.presign_download(key, expires).await
    }
}

#[async_trait]
impl PhotoFileReader for StoredPhotoObjects {
    async fn read(&self, key: &str, max_bytes: u64) -> Result<Vec<u8>, BoxError> {
        Ok(self.store.read(key, max_bytes).await?)
    }
}

#[async_trait]
impl PhotoFileWriter for StoredPhotoObjects {
    async fn write(&self, key: &str, content_type: &str, data: Vec<u8>) -> Result<(), BoxError> {
        Ok(self.store.write(key, content_type, data).await?)
    }

    async fn remove(&self, key: &str) -> Result<(), BoxError> {
        Ok(self.store.remove(key).await?)
    }
}

#[async_trait]
impl PhotoObjects for StoredPhotoObjects {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> Result<String, BoxError> {
        Ok(self
            .store
            .presign_upload(key, content_type, size_bytes, expires)
            .await?)
    }

    async fn stat(&self, key: &str) -> Result<ObjectInfo, BoxError> {
        let info = self.store.stat(key).await?;
        Ok(ObjectInfo {
            size: info.size,
            content_type: info.content_type,
        })
    }
}

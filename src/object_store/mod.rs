mod s3;
mod sniff;

use std::time::Duration;

use async_trait::async_trait;

pub use s3::{S3Store, config_from_env, config_from_lookup};

const DEFAULT_REGION: &str = "auto";

#[derive(Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub use_ssl: bool,
    pub path_style: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub size: i64,
    pub content_type: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "S3_ENDPOINT, S3_BUCKET, S3_ACCESS_KEY_ID and S3_SECRET_ACCESS_KEY must all be set together"
    )]
    IncompleteConfig,
    #[error("create storage client: {0}")]
    CreateClient(String),
    #[error("{operation}: {reason}")]
    Operation {
        operation: &'static str,
        reason: String,
        code: Option<String>,
    },
    #[error("object is larger than {0} bytes")]
    TooLarge(u64),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> Result<String, Error>;

    async fn presign_download(&self, key: &str, expires: Duration) -> Result<String, Error>;

    async fn presign_cacheable_download(
        &self,
        key: &str,
        expires: Duration,
    ) -> Result<String, Error> {
        self.presign_download(key, expires).await
    }

    async fn stat(&self, key: &str) -> Result<Info, Error>;

    async fn read(&self, key: &str, max_bytes: u64) -> Result<Vec<u8>, Error>;

    async fn write(&self, key: &str, content_type: &str, data: Vec<u8>) -> Result<(), Error>;

    async fn remove(&self, _key: &str) -> Result<(), Error> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;

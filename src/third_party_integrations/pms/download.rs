use std::io::Read;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_ENCODING};
use url::Url;

use super::text::with_scheme;
use super::{MAX_PHOTO_BYTES, PhotoFetcher};
use crate::listings::BoxError;
use crate::public_web;

#[derive(Debug, thiserror::Error)]
pub enum PhotoError {
    #[error("photo could not be downloaded")]
    Refused,
    #[error("photo could not be downloaded: status {0}")]
    Status(u16),
    #[error("photo could not be downloaded: size")]
    Size,
    #[error("download photo: {0}")]
    Download(#[source] BoxError),
    #[error("read photo: {0}")]
    Read(#[source] BoxError),
}

impl PhotoError {
    pub fn is_refused(&self) -> bool {
        matches!(self, Self::Refused | Self::Status(_) | Self::Size)
    }

    pub fn is_temporary(&self) -> bool {
        matches!(
            self,
            Self::Download(_) | Self::Read(_) | Self::Status(408 | 429 | 500..=599)
        )
    }
}

pub struct WebPhotoFetcher {
    client: public_web::Client,
}

impl WebPhotoFetcher {
    pub fn new(client: public_web::Client) -> Self {
        Self { client }
    }

    pub async fn download(&self, address: &str) -> Result<(Vec<u8>, &'static str), PhotoError> {
        let target = https_target(&with_scheme(address)).ok_or(PhotoError::Refused)?;
        let mut response = self
            .client
            .get(target)
            .map_err(|error| PhotoError::Download(error.into()))?
            .header(ACCEPT_ENCODING, "gzip")
            .send()
            .await
            .map_err(|error| PhotoError::Download(error.without_url().into()))?;
        if response.status() != StatusCode::OK {
            return Err(PhotoError::Status(response.status().as_u16()));
        }
        let compressed = response
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"gzip"));
        let mut body = Vec::new();
        while body.len() <= MAX_PHOTO_BYTES {
            match response.chunk().await {
                Ok(Some(chunk)) => body.extend_from_slice(&chunk),
                Ok(None) => break,
                Err(error) => return Err(PhotoError::Read(error.without_url().into())),
            }
        }
        let data = if compressed { inflate(&body)? } else { body };
        if data.is_empty() || data.len() > MAX_PHOTO_BYTES {
            return Err(PhotoError::Size);
        }
        let content_type = detect_content_type(&data);
        Ok((data, content_type))
    }
}

fn inflate(compressed: &[u8]) -> Result<Vec<u8>, PhotoError> {
    let mut data = Vec::new();
    flate2::read::MultiGzDecoder::new(compressed)
        .take(MAX_PHOTO_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|error| PhotoError::Read(error.into()))?;
    Ok(data)
}

pub(super) fn https_target(address: &str) -> Option<Url> {
    let (scheme, rest) = address.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains('\\')
        || address.bytes().any(|byte| byte.is_ascii_control())
    {
        return None;
    }
    Url::parse(address).ok().filter(Url::has_host)
}

pub(super) fn detect_content_type(data: &[u8]) -> &'static str {
    if data.starts_with(b"\xFF\xD8\xFF") {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG\x0D\x0A\x1A\x0A") {
        "image/png"
    } else if data.starts_with(b"RIFF") && data.get(8..14) == Some(b"WEBPVP".as_slice()) {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

#[async_trait]
impl PhotoFetcher for WebPhotoFetcher {
    async fn fetch(&self, address: &str) -> Result<(Vec<u8>, String), BoxError> {
        let (data, content_type) = self.download(address).await?;
        Ok((data, content_type.to_owned()))
    }
}

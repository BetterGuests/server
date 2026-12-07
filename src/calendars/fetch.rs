use std::io::Read;

use async_trait::async_trait;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, USER_AGENT};
use url::Url;

use super::{Error, Fetcher, MAX_FEED_BYTES};
use crate::public_web;

pub struct WebFetcher {
    client: public_web::Client,
}

impl WebFetcher {
    pub fn new(client: public_web::Client) -> Self {
        Self { client }
    }
}

#[async_trait]
impl Fetcher for WebFetcher {
    async fn fetch(&self, address: &str) -> Result<Vec<u8>, Error> {
        let target = Url::parse(address).map_err(|_| Error::Unreachable)?;
        let mut response = self
            .client
            .get(target)
            .map_err(|_| Error::Unreachable)?
            .header(ACCEPT, "text/calendar, text/plain;q=0.8")
            .header(USER_AGENT, "BetterGuests-Calendar/1.0")
            .header(ACCEPT_ENCODING, "gzip")
            .send()
            .await
            .map_err(|_| Error::Unreachable)?;
        if response.status() != StatusCode::OK {
            return Err(Error::Unreachable);
        }
        let compressed = response
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"gzip"));
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unreachable)? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_FEED_BYTES {
                return Err(Error::TooLarge);
            }
        }
        if compressed && !body.is_empty() {
            body = inflate(&body)?;
        }
        if body.len() > MAX_FEED_BYTES {
            return Err(Error::TooLarge);
        }
        Ok(body)
    }
}

fn inflate(compressed: &[u8]) -> Result<Vec<u8>, Error> {
    let mut data = Vec::new();
    flate2::read::MultiGzDecoder::new(compressed)
        .take(MAX_FEED_BYTES as u64 + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Unreachable)?;
    Ok(data)
}

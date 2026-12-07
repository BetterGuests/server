use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue};
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::Error;

pub const HEADER_TIMESTAMP: &str = "x-identity-timestamp";
pub const HEADER_ACCOUNT: &str = "x-identity-account";
pub const HEADER_NONCE: &str = "x-identity-nonce";
pub const HEADER_SIGNATURE: &str = "x-identity-signature";
const SIGNATURE_WINDOW: TimeDelta = TimeDelta::minutes(2);
pub(crate) const MIN_SECRET_BYTES: usize = 32;
const MAX_NONCE_BYTES: usize = 64;

pub(super) struct Signed<'a> {
    pub method: &'a str,
    pub request_uri: &'a str,
    pub timestamp: &'a str,
    pub account: &'a str,
    pub nonce: &'a str,
    pub body: &'a [u8],
}

pub(super) fn mac(secret: &[u8], signed: &Signed<'_>) -> Result<Hmac<Sha256>, Error> {
    let body_hash = hex::encode(Sha256::digest(signed.body));
    let payload = [
        signed.method,
        signed.request_uri,
        signed.timestamp,
        signed.account,
        signed.nonce,
        &body_hash,
    ]
    .join("\n");
    let mut mac = Hmac::<Sha256>::new_from_slice(secret)
        .map_err(|error| Error::Internal(error.to_string()))?;
    mac.update(payload.as_bytes());
    Ok(mac)
}

fn header_value(value: &str) -> Result<HeaderValue, Error> {
    HeaderValue::from_str(value).map_err(|error| Error::Internal(error.to_string()))
}

pub fn sign(
    headers: &mut HeaderMap,
    method: &str,
    request_uri: &str,
    secret: &[u8],
    account: Uuid,
    body: &[u8],
    now: DateTime<Utc>,
) -> Result<(), Error> {
    if secret.len() < MIN_SECRET_BYTES {
        return Err(Error::WeakServiceSecret);
    }
    let timestamp = now.timestamp().to_string();
    let nonce = Uuid::new_v4().to_string();
    let account = account.to_string();
    let signature = mac(
        secret,
        &Signed {
            method,
            request_uri,
            timestamp: &timestamp,
            account: &account,
            nonce: &nonce,
            body,
        },
    )?
    .finalize()
    .into_bytes();
    headers.insert(HEADER_TIMESTAMP, header_value(&timestamp)?);
    headers.insert(HEADER_ACCOUNT, header_value(&account)?);
    headers.insert(HEADER_NONCE, header_value(&nonce)?);
    headers.insert(HEADER_SIGNATURE, header_value(&hex::encode(signature))?);
    Ok(())
}

#[async_trait]
pub trait NonceStore: Send + Sync {
    async fn remember_nonce(&self, nonce: &str) -> Result<bool, Error>;
}

type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct Verifier {
    secret: Vec<u8>,
    now: Clock,
    seen: Mutex<HashMap<String, DateTime<Utc>>>,
    nonces: Option<Arc<dyn NonceStore>>,
}

impl Verifier {
    pub fn new(secret: &[u8]) -> Result<Self, Error> {
        if secret.len() < MIN_SECRET_BYTES {
            return Err(Error::WeakServiceSecret);
        }
        Ok(Self {
            secret: secret.to_vec(),
            now: Arc::new(Utc::now),
            seen: Mutex::new(HashMap::new()),
            nonces: None,
        })
    }

    pub fn with_nonce_store(mut self, store: Arc<dyn NonceStore>) -> Self {
        self.nonces = Some(store);
        self
    }

    pub fn with_clock(mut self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) -> Self {
        self.now = Arc::new(now);
        self
    }

    pub async fn verify(
        &self,
        method: &str,
        request_uri: &str,
        headers: &HeaderMap,
        body: &[u8],
    ) -> Result<Uuid, Error> {
        let header = |name: &str| {
            headers
                .get(name)
                .map(|value| value.to_str().map_err(|_| Error::BadSignature))
                .unwrap_or(Ok(""))
        };
        let timestamp = header(HEADER_TIMESTAMP)?;
        let account_header = header(HEADER_ACCOUNT)?;
        let nonce = header(HEADER_NONCE)?;
        let signature = hex::decode(header(HEADER_SIGNATURE)?).map_err(|_| Error::BadSignature)?;
        if timestamp.is_empty() || nonce.is_empty() || nonce.len() > MAX_NONCE_BYTES {
            return Err(Error::BadSignature);
        }
        let account = Uuid::parse_str(account_header).map_err(|_| Error::BadSignature)?;
        let signed_at = timestamp
            .parse::<i64>()
            .ok()
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
            .ok_or(Error::BadSignature)?;
        let now = (self.now)();
        let age = now.signed_duration_since(signed_at);
        if age > SIGNATURE_WINDOW || -age > SIGNATURE_WINDOW {
            return Err(Error::BadSignature);
        }
        mac(
            &self.secret,
            &Signed {
                method,
                request_uri,
                timestamp,
                account: account_header,
                nonce,
                body,
            },
        )?
        .verify_slice(&signature)
        .map_err(|_| Error::BadSignature)?;
        if !self.remember(nonce, now) {
            return Err(Error::BadSignature);
        }
        if let Some(nonces) = &self.nonces
            && !matches!(nonces.remember_nonce(nonce).await, Ok(true))
        {
            return Err(Error::BadSignature);
        }
        Ok(account)
    }

    fn remember(&self, nonce: &str, now: DateTime<Utc>) -> bool {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        seen.retain(|_, at| now.signed_duration_since(*at) <= SIGNATURE_WINDOW * 2);
        if seen.contains_key(nonce) {
            return false;
        }
        seen.insert(nonce.to_owned(), now);
        true
    }
}

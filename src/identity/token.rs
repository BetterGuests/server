use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rand::TryRngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::Error;

pub const HANDOFF_LIFETIME: Duration = Duration::from_secs(10 * 60);
const HANDOFF_TOKEN_BYTES: usize = 32;

pub fn new_handoff_token() -> Result<(String, Vec<u8>), Error> {
    let mut raw = [0u8; HANDOFF_TOKEN_BYTES];
    OsRng
        .try_fill_bytes(&mut raw)
        .map_err(|error| Error::Internal(format!("handoff token: {error}")))?;
    let token = URL_SAFE_NO_PAD.encode(raw);
    let hash = hash_handoff_token(&token);
    Ok((token, hash))
}

pub fn hash_handoff_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

#[derive(Debug, Clone)]
pub struct Handoff {
    pub session_id: Uuid,
    pub account_id: Uuid,
    pub hash: Vec<u8>,
    pub expires_at: DateTime<Utc>,
    pub used_at: Option<DateTime<Utc>>,
}

impl Handoff {
    pub fn redeemable(
        &self,
        presented: &str,
        account_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), Error> {
        let matches: bool = hash_handoff_token(presented).ct_eq(&self.hash).into();
        if !matches || self.used_at.is_some() || now >= self.expires_at {
            return Err(Error::HandoffInvalid);
        }
        if account_id != self.account_id {
            return Err(Error::HandoffAccount);
        }
        Ok(())
    }
}

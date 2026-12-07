use hmac::{Hmac, Mac};
use sha2::Sha256;

const MIN_KEY_BYTES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HashError {
    #[error("TRUST_HASH_KEY must be at least 32 random bytes, hex-encoded (64+ hex characters)")]
    WeakHashKey,
    #[error("not an E.164 phone number")]
    InvalidPhone,
    #[error("not a card fingerprint")]
    InvalidCard,
}

#[derive(Clone)]
pub struct Hasher {
    keyed: Hmac<Sha256>,
}

impl Hasher {
    pub fn new(hex_key: &str) -> Result<Self, HashError> {
        let key = hex::decode(hex_key.trim()).map_err(|_| HashError::WeakHashKey)?;
        if key.len() < MIN_KEY_BYTES {
            return Err(HashError::WeakHashKey);
        }
        let keyed = Hmac::new_from_slice(&key).map_err(|_| HashError::WeakHashKey)?;
        Ok(Self { keyed })
    }

    fn sum(&self, kind: &str, value: &str) -> Vec<u8> {
        let mut mac = self.keyed.clone();
        mac.update(kind.as_bytes());
        mac.update(&[0]);
        mac.update(value.as_bytes());
        mac.finalize().into_bytes().to_vec()
    }

    pub fn phone(&self, number: &str) -> Result<Vec<u8>, HashError> {
        let number = number.trim();
        let digits = number
            .strip_prefix('+')
            .filter(|_| (8..=16).contains(&number.len()))
            .ok_or(HashError::InvalidPhone)?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(HashError::InvalidPhone);
        }
        Ok(self.sum("phone", number))
    }

    pub fn card(&self, fingerprint: &str) -> Result<Vec<u8>, HashError> {
        let fingerprint = fingerprint.trim();
        if fingerprint.is_empty() || fingerprint.len() > 64 {
            return Err(HashError::InvalidCard);
        }
        Ok(self.sum("card", fingerprint))
    }
}

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::{Choice, ConstantTimeEq};

const MAX_AGE: TimeDelta = TimeDelta::minutes(5);
const SECRET_PREFIX: &str = "whsec_";
const VERSION_PREFIX: &str = "v1,";

#[derive(Clone)]
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn parse(value: &str) -> Option<Self> {
        let key = STANDARD.decode(value.strip_prefix(SECRET_PREFIX)?).ok()?;
        (!key.is_empty()).then_some(Self(key))
    }

    fn sign(&self, id: &str, timestamp: &str, body: &[u8]) -> Vec<u8> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.0).expect("HMAC takes a secret of any length");
        mac.update(id.as_bytes());
        mac.update(b".");
        mac.update(timestamp.as_bytes());
        mac.update(b".");
        mac.update(body);
        mac.finalize().into_bytes().to_vec()
    }

    pub fn signed(
        &self,
        id: &str,
        timestamp: &str,
        signatures: &str,
        body: &[u8],
        now: DateTime<Utc>,
    ) -> bool {
        let recent = timestamp
            .parse()
            .ok()
            .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
            .is_some_and(|signed_at| (now - signed_at).abs() <= MAX_AGE);
        if id.is_empty() || !recent {
            return false;
        }
        let expected = self.sign(id, timestamp, body);
        signatures
            .split_whitespace()
            .filter_map(|entry| STANDARD.decode(entry.strip_prefix(VERSION_PREFIX)?).ok())
            .fold(Choice::from(0), |matched, candidate| {
                matched | candidate.ct_eq(&expected)
            })
            .into()
    }

    #[cfg(test)]
    pub fn header(&self, id: &str, timestamp: &str, body: &[u8]) -> String {
        format!(
            "{VERSION_PREFIX}{}",
            STANDARD.encode(self.sign(id, timestamp, body))
        )
    }
}

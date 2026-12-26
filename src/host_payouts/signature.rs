use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::{Choice, ConstantTimeEq};

const MAX_AGE: TimeDelta = TimeDelta::minutes(5);

pub struct Signature<'a> {
    timestamp: &'a str,
    signed_at: DateTime<Utc>,
    candidates: Vec<Vec<u8>>,
}

fn expected(secret: &str, timestamp: &str, body: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret.as_bytes())
        .expect("HMAC takes a secret of any length");
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.finalize().into_bytes().to_vec()
}

impl<'a> Signature<'a> {
    pub fn parse(header: &'a str) -> Option<Self> {
        let entries = || {
            header
                .split(',')
                .filter_map(|entry| entry.trim().split_once('='))
        };
        let (_, timestamp) = entries().find(|(name, _)| *name == "t")?;
        let signed_at = DateTime::from_timestamp(timestamp.parse().ok()?, 0)?;
        let candidates: Vec<Vec<u8>> = entries()
            .filter(|(name, _)| *name == "v1")
            .filter_map(|(_, value)| hex::decode(value).ok())
            .collect();
        (!candidates.is_empty()).then_some(Self {
            timestamp,
            signed_at,
            candidates,
        })
    }

    pub fn is_recent(&self, now: DateTime<Utc>) -> bool {
        (now - self.signed_at).abs() <= MAX_AGE
    }

    pub fn matches(&self, secret: &str, body: &[u8]) -> bool {
        if secret.is_empty() {
            return false;
        }
        let expected = expected(secret, self.timestamp, body);
        self.candidates
            .iter()
            .fold(Choice::from(0), |matched, candidate| {
                matched | candidate.ct_eq(&expected)
            })
            .into()
    }
}

#[cfg(test)]
pub fn sign(secret: &str, signed_at: DateTime<Utc>, body: &str) -> String {
    let timestamp = signed_at.timestamp().to_string();
    let signature = hex::encode(expected(secret, &timestamp, body.as_bytes()));
    format!("t={timestamp},v1={signature}")
}

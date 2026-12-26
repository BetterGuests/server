use chrono::{DateTime, Utc};

use crate::host_payouts::signature::Signature;

pub const SIGNATURE_HEADER: &str = "X-Repull-Signature";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BadSignature {
    #[error("the signature could not be read")]
    Unreadable,
    #[error("the signature is outside the 5-minute window")]
    TooOld,
    #[error("the signature does not match")]
    Wrong,
}

pub fn verify_signature(
    secret: &str,
    header: &str,
    raw_body: &[u8],
    now: DateTime<Utc>,
) -> Result<(), BadSignature> {
    let signature = Signature::parse(header).ok_or(BadSignature::Unreadable)?;
    if !signature.is_recent(now) {
        return Err(BadSignature::TooOld);
    }
    if !signature.matches(secret, raw_body) {
        return Err(BadSignature::Wrong);
    }
    Ok(())
}

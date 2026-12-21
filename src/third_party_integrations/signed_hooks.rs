use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;

pub const MAX_SKEW: TimeDelta = TimeDelta::minutes(5);
const MILLISECOND_TIMESTAMPS_FROM: i64 = 100_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rejection {
    Unsigned,
    Stale,
    Forged,
}

fn signed_at(timestamp: &str) -> Option<DateTime<Utc>> {
    let value: i64 = timestamp.trim().parse().ok()?;
    if value >= MILLISECOND_TIMESTAMPS_FROM {
        DateTime::from_timestamp_millis(value)
    } else {
        DateTime::from_timestamp(value, 0)
    }
}

fn expected(secret: &[u8], timestamp: &str, body: &[u8]) -> Option<Vec<u8>> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret).ok()?;
    mac.update(timestamp.trim().as_bytes());
    mac.update(b".");
    mac.update(body);
    Some(mac.finalize().into_bytes().to_vec())
}

pub fn verify<'a>(
    secret: &[u8],
    timestamp: &str,
    signatures: impl IntoIterator<Item = &'a str>,
    body: &[u8],
    now: DateTime<Utc>,
) -> Result<(), Rejection> {
    if secret.is_empty() || timestamp.trim().is_empty() {
        return Err(Rejection::Unsigned);
    }
    let at = signed_at(timestamp).ok_or(Rejection::Unsigned)?;
    if (now - at).abs() > MAX_SKEW {
        return Err(Rejection::Stale);
    }
    let expected = expected(secret, timestamp, body).ok_or(Rejection::Unsigned)?;
    let matched = signatures
        .into_iter()
        .filter_map(|signature| hex::decode(signature.trim()).ok())
        .any(|given| bool::from(given.ct_eq(&expected)));
    if matched {
        Ok(())
    } else {
        Err(Rejection::Forged)
    }
}

#[cfg(test)]
pub fn sign(secret: &[u8], timestamp: &str, body: &[u8]) -> String {
    expected(secret, timestamp, body)
        .map(hex::encode)
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_768_473_000, 0).unwrap()
    }

    #[test]
    fn a_signature_over_the_timestamp_and_raw_body_passes() {
        let body = br#"{"event":"booking"}"#;
        let signature = sign(b"secret", "1768473000", body);
        assert_eq!(
            verify(b"secret", "1768473000", [signature.as_str()], body, now()),
            Ok(())
        );
    }

    #[test]
    fn millisecond_timestamps_are_read_as_milliseconds() {
        let body = b"{}";
        let signature = sign(b"secret", "1768473000000", body);
        assert_eq!(
            verify(
                b"secret",
                "1768473000000",
                [signature.as_str()],
                body,
                now()
            ),
            Ok(())
        );
    }

    #[test]
    fn any_signature_in_a_rotation_list_may_match() {
        let body = b"{}";
        let current = sign(b"new", "1768473000", body);
        let header = format!("{},{current}", sign(b"old", "1768473000", body));
        assert_eq!(
            verify(b"new", "1768473000", header.split(','), body, now()),
            Ok(())
        );
    }

    #[test]
    fn a_changed_body_a_wrong_secret_or_an_old_timestamp_is_refused() {
        let body = br#"{"amount":"100.00"}"#;
        let signature = sign(b"secret", "1768473000", body);
        assert_eq!(
            verify(
                b"secret",
                "1768473000",
                [signature.as_str()],
                br#"{"amount":"1.00"}"#,
                now()
            ),
            Err(Rejection::Forged)
        );
        assert_eq!(
            verify(b"other", "1768473000", [signature.as_str()], body, now()),
            Err(Rejection::Forged)
        );
        let late = now() + MAX_SKEW + TimeDelta::seconds(1);
        assert_eq!(
            verify(b"secret", "1768473000", [signature.as_str()], body, late),
            Err(Rejection::Stale)
        );
    }

    #[test]
    fn a_missing_secret_or_timestamp_is_never_accepted() {
        assert_eq!(
            verify(b"", "1768473000", ["00"], b"{}", now()),
            Err(Rejection::Unsigned)
        );
        assert_eq!(
            verify(b"secret", "", ["00"], b"{}", now()),
            Err(Rejection::Unsigned)
        );
        assert_eq!(
            verify(b"secret", "soon", ["00"], b"{}", now()),
            Err(Rejection::Unsigned)
        );
    }
}

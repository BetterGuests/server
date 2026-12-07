use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

pub const VALID_SECONDS: i64 = 15 * 60;

pub struct Quote<'a> {
    pub authorization: &'a str,
    pub listing_id: &'a str,
    pub check_in: &'a str,
    pub check_out: &'a str,
    pub total_cents: i64,
}

#[derive(Debug, PartialEq)]
pub enum Refusal {
    Expired,
    Mismatch,
}

#[derive(Clone)]
pub struct Confirmations {
    secret: Vec<u8>,
}

impl Confirmations {
    pub fn new(secret: &str) -> Self {
        Self {
            secret: secret.as_bytes().to_vec(),
        }
    }

    pub fn issue(&self, quote: &Quote, now: i64) -> String {
        let expires = now + VALID_SECONDS;
        let signature = hex::encode(self.mac(quote, expires).finalize().into_bytes());
        format!("{expires}.{signature}")
    }

    pub fn check(&self, quote: &Quote, token: &str, now: i64) -> Result<(), Refusal> {
        let (expiry, signature) = token.split_once('.').unwrap_or((token, ""));
        let expires: i64 = expiry.parse().map_err(|_| Refusal::Expired)?;
        if now > expires {
            return Err(Refusal::Expired);
        }
        let signature = hex::decode(signature).map_err(|_| Refusal::Mismatch)?;
        self.mac(quote, expires)
            .verify_slice(&signature)
            .map_err(|_| Refusal::Mismatch)
    }

    fn mac(&self, quote: &Quote, expires: i64) -> Hmac<Sha256> {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts any key length");
        let message = format!(
            "{}|{}|{}|{}|{}|{}",
            hex::encode(Sha256::digest(quote.authorization.as_bytes())),
            quote.listing_id.to_lowercase(),
            quote.check_in,
            quote.check_out,
            quote.total_cents,
            expires
        );
        mac.update(message.as_bytes());
        mac
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote(authorization: &str) -> Quote<'_> {
        Quote {
            authorization,
            listing_id: "11111111-2222-3333-4444-555555555555",
            check_in: "2026-12-10",
            check_out: "2026-12-12",
            total_cents: 20000,
        }
    }

    #[test]
    fn signs_exactly_as_the_go_server_does() {
        let confirmations = Confirmations::new("0123456789abcdef0123456789abcdef");
        assert_eq!(
            confirmations.issue(&quote("Bearer a"), 1900 - VALID_SECONDS),
            "1900.008622db52c7513cb1aa2cbce8baf48e8971c66193c126697a6070382c9e860e"
        );
    }

    #[test]
    fn refuses_another_guest_and_an_old_quote() {
        let confirmations = Confirmations::new("0123456789abcdef0123456789abcdef");
        let token = confirmations.issue(&quote("Bearer a"), 1000);
        assert_eq!(
            confirmations.check(&quote("Bearer a"), &token, 1000),
            Ok(())
        );
        assert_eq!(
            confirmations.check(&quote("Bearer b"), &token, 1000),
            Err(Refusal::Mismatch)
        );
        assert_eq!(
            confirmations.check(&quote("Bearer a"), &token, 1001 + VALID_SECONDS),
            Err(Refusal::Expired)
        );
    }
}

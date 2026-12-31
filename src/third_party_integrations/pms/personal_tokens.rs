use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use tokio::time::Instant;
use uuid::Uuid;
use zeroize::Zeroize;

use super::{Error, HostTokens, MAX_CREDENTIAL_LENGTH, ProviderName};

const KEY_LABEL: &[u8] = b"better-guests personal access token kept at rest";
const NONCE_BYTES: usize = 12;
pub const MIN_KEY_BYTES: usize = 32;
const PERSONAL_TOKEN_PROVIDERS: [ProviderName; 1] = [ProviderName::HOSPITABLE];

#[async_trait]
pub trait TokenVault: Send + Sync {
    async fn keep_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        sealed: &str,
    ) -> Result<(), Error>;
    async fn kept_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Result<Option<String>, Error>;
    async fn forget_token(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error>;
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("PMS_TOKEN_KEY must be at least 32 characters")]
pub struct WeakKey;

pub struct PersonalTokens {
    cipher: Aes256Gcm,
    vault: Arc<dyn TokenVault>,
}

impl std::fmt::Debug for PersonalTokens {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("PersonalTokens([redacted])")
    }
}

fn bound_to(host_id: Uuid, provider: &ProviderName) -> Vec<u8> {
    [
        host_id.as_bytes().as_slice(),
        b"|",
        provider.as_str().as_bytes(),
    ]
    .concat()
}

impl PersonalTokens {
    pub fn new(secret: &str, vault: Arc<dyn TokenVault>) -> Result<Self, WeakKey> {
        if secret.trim().len() < MIN_KEY_BYTES {
            return Err(WeakKey);
        }
        let mut key: [u8; 32] = Sha256::new()
            .chain_update(KEY_LABEL)
            .chain_update(secret.trim().as_bytes())
            .finalize()
            .into();
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key));
        key.zeroize();
        Ok(Self { cipher, vault })
    }

    pub fn accepts(&self, provider: &ProviderName) -> bool {
        PERSONAL_TOKEN_PROVIDERS.contains(provider)
    }

    pub fn seal(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        token: &str,
    ) -> Result<String, Error> {
        let nonce: [u8; NONCE_BYTES] = rand::random();
        let aad = bound_to(host_id, provider);
        let sealed = self
            .cipher
            .encrypt(
                Nonce::from_slice(&nonce),
                Payload {
                    msg: token.as_bytes(),
                    aad: &aad,
                },
            )
            .map_err(|_| Error::Other("seal personal access token".into()))?;
        Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &sealed].concat()))
    }

    pub fn open(&self, host_id: Uuid, provider: &ProviderName, sealed: &str) -> Option<String> {
        let data = URL_SAFE_NO_PAD.decode(sealed).ok()?;
        let (nonce, sealed) = data.split_at_checked(NONCE_BYTES)?;
        let aad = bound_to(host_id, provider);
        let plain = self
            .cipher
            .decrypt(
                Nonce::from_slice(nonce),
                Payload {
                    msg: sealed,
                    aad: &aad,
                },
            )
            .ok()?;
        String::from_utf8(plain)
            .ok()
            .filter(|token| !token.is_empty())
    }

    pub async fn keep(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        token: &str,
    ) -> Result<(), Error> {
        let token = token.trim();
        if !self.accepts(provider) {
            return Err(Error::UnknownProvider);
        }
        if token.is_empty() || token.len() > MAX_CREDENTIAL_LENGTH {
            return Err(Error::CredentialsRefused);
        }
        let sealed = self.seal(host_id, provider, token)?;
        self.vault.keep_token(host_id, provider, &sealed).await
    }

    pub async fn forget(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        if !self.accepts(provider) {
            return Err(Error::UnknownProvider);
        }
        self.vault.forget_token(host_id, provider).await
    }

    pub async fn holds(&self, host_id: Uuid, provider: &ProviderName) -> Result<bool, Error> {
        if !self.accepts(provider) {
            return Ok(false);
        }
        let Some(sealed) = self.vault.kept_token(host_id, provider).await? else {
            return Ok(false);
        };
        let opens = self.open(host_id, provider, &sealed).is_some();
        if !opens {
            tracing::error!(host = %host_id, %provider, "saved personal access token does not open with this key");
        }
        Ok(opens)
    }
}

#[async_trait]
impl HostTokens for PersonalTokens {
    async fn access_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        _: Instant,
    ) -> Result<String, Error> {
        if !self.accepts(provider) {
            return Err(Error::SignInExpired);
        }
        let sealed = self
            .vault
            .kept_token(host_id, provider)
            .await?
            .ok_or(Error::SignInExpired)?;
        self.open(host_id, provider, &sealed)
            .ok_or(Error::SignInExpired)
    }

    async fn renew(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        _: &str,
        _: Instant,
    ) -> Result<String, Error> {
        tracing::warn!(host = %host_id, %provider, "personal access token refused");
        Err(Error::CredentialsRefused)
    }
}

pub struct EitherTokens {
    pub personal: Option<Arc<PersonalTokens>>,
    pub sign_ins: Arc<dyn HostTokens>,
}

impl EitherTokens {
    async fn personal_for(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
    ) -> Option<&PersonalTokens> {
        let personal = self.personal.as_deref()?;
        match personal.holds(host_id, provider).await {
            Ok(true) => Some(personal),
            Ok(false) => None,
            Err(error) => {
                tracing::warn!(host = %host_id, %provider, %error, "read personal access token");
                None
            }
        }
    }
}

#[async_trait]
impl HostTokens for EitherTokens {
    async fn access_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        deadline: Instant,
    ) -> Result<String, Error> {
        match self.personal_for(host_id, provider).await {
            Some(personal) => personal.access_token(host_id, provider, deadline).await,
            None => {
                self.sign_ins
                    .access_token(host_id, provider, deadline)
                    .await
            }
        }
    }

    async fn renew(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        refused_token: &str,
        deadline: Instant,
    ) -> Result<String, Error> {
        match self.personal_for(host_id, provider).await {
            Some(personal) => {
                let refused = match personal
                    .renew(host_id, provider, refused_token, deadline)
                    .await
                {
                    Err(error) if matches!(error.kind(), Error::CredentialsRefused) => error,
                    outcome => return outcome,
                };
                match self
                    .sign_ins
                    .access_token(host_id, provider, deadline)
                    .await
                {
                    Err(error) if matches!(error.kind(), Error::SignInExpired) => Err(refused),
                    outcome => outcome,
                }
            }
            None => {
                self.sign_ins
                    .renew(host_id, provider, refused_token, deadline)
                    .await
            }
        }
    }
}

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use async_trait::async_trait;
use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::{DecodePaddingMode, Engine};
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::time::Instant;
use url::Url;
use uuid::Uuid;

use super::client::within;
use super::{
    Authorizer, Error, Grant, HospitableSource, HostTokens, KeptTokens, MAX_CREDENTIAL_LENGTH,
    PROVIDER_DEADLINE, PassOpener, ProviderName, Quoter, SealedTokens, SignInVault, SignIns,
    Source,
};
use crate::web;

const STATE_LIFETIME: TimeDelta = TimeDelta::minutes(15);
const PASS_LIFETIME: TimeDelta = TimeDelta::hours(1);
const REFRESH_BEFORE_EXPIRY: TimeDelta = TimeDelta::minutes(5);
const LONGEST_TOKEN_LIFETIME: TimeDelta = TimeDelta::days(366);
const KEY_LABEL: &[u8] = b"better-guests property system sign in";
const VAULT_KEY_LABEL: &[u8] = b"better-guests property system sign in kept at rest";
const NONCE_BYTES: usize = 12;
const SAVE_DEADLINE: Duration = Duration::from_secs(5);
const SAVE_ATTEMPTS: usize = 3;

const URL_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::URL_SAFE,
    GeneralPurposeConfig::new()
        .with_encode_padding(false)
        .with_decode_padding_mode(DecodePaddingMode::RequireNone)
        .with_decode_allow_trailing_bits(true),
);

const PURPOSE_STATE: &str = "state";
const PURPOSE_PASS: &str = "pass";

pub struct App {
    pub provider: ProviderName,
    pub client_secret: String,
    pub authorizer: Arc<dyn Authorizer>,
    pub source: Option<Arc<dyn Source>>,
    pub quoter: Option<Arc<dyn Quoter>>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ConfigError {
    #[error("{0}_CLIENT_ID and {0}_CLIENT_SECRET must be set together")]
    HalfConfigured(String),
    #[error("APP_WEB_URL must be an https address, or localhost, to sign in to a property system")]
    UnsafeWebAddress,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Sealed {
    purpose: String,
    provider: ProviderName,
    host: Uuid,
    #[serde(serialize_with = "web::rfc3339")]
    expires: DateTime<Utc>,
    #[serde(skip_serializing_if = "String::is_empty")]
    token: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct HeldTokens {
    provider: ProviderName,
    host: Uuid,
    access_token: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    refresh_token: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    previous_refresh_token: String,
}

struct Sealer {
    cipher: Aes256Gcm,
}

impl Sealer {
    fn for_secret(secret: &str, label: &[u8]) -> Self {
        let mut derived =
            <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).expect("HMAC key");
        derived.update(label);
        let key = derived.finalize().into_bytes();
        Self {
            cipher: Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key)),
        }
    }

    fn close(&self, content: &impl Serialize) -> Result<String, Error> {
        let plain = serde_json::to_vec(content).map_err(|error| Error::Other(error.into()))?;
        let nonce: [u8; NONCE_BYTES] = rand::random();
        let sealed = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce), plain.as_slice())
            .map_err(|error| Error::Other(error.to_string().into()))?;
        Ok(URL_BASE64.encode([nonce.as_slice(), &sealed].concat()))
    }

    fn open<T: DeserializeOwned>(&self, value: &str) -> Option<T> {
        let data = URL_BASE64.decode(value.replace(['\r', '\n'], "")).ok()?;
        let (nonce, sealed) = data.split_at_checked(NONCE_BYTES)?;
        let plain = self.cipher.decrypt(Nonce::from_slice(nonce), sealed).ok()?;
        serde_json::from_slice(&plain).ok()
    }
}

pub(in crate::third_party_integrations) struct HostState {
    seal: Sealer,
    purpose: &'static str,
    lifetime: TimeDelta,
}

impl HostState {
    pub(in crate::third_party_integrations) fn new(
        secret: &str,
        label: &[u8],
        purpose: &'static str,
        lifetime: TimeDelta,
    ) -> Self {
        Self {
            seal: Sealer::for_secret(secret, label),
            purpose,
            lifetime,
        }
    }

    pub(in crate::third_party_integrations) fn issue(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        now: DateTime<Utc>,
    ) -> Result<String, Error> {
        self.seal.close(&Sealed {
            purpose: self.purpose.to_owned(),
            provider: provider.clone(),
            host: host_id,
            expires: now + self.lifetime,
            token: String::new(),
        })
    }

    pub(in crate::third_party_integrations) fn issued_at(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        value: &str,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        self.seal
            .open::<Sealed>(value)
            .filter(|opened| {
                opened.purpose == self.purpose
                    && opened.provider == *provider
                    && opened.host == host_id
                    && opened.token.is_empty()
                    && now < opened.expires
            })
            .map(|opened| opened.expires - self.lifetime)
    }
}

struct SignInApp {
    authorizer: Arc<dyn Authorizer>,
    seal: Sealer,
    vault_seal: Sealer,
}

type RenewalLock = Arc<tokio::sync::Mutex<()>>;

pub struct SignInService {
    apps: HashMap<ProviderName, SignInApp>,
    vault: Option<Arc<dyn SignInVault>>,
    renewals: Mutex<HashMap<(Uuid, ProviderName), RenewalLock>>,
    now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl SignInService {
    pub fn new(apps: &[App]) -> Self {
        let apps = apps
            .iter()
            .map(|app| {
                let signing = SignInApp {
                    authorizer: app.authorizer.clone(),
                    seal: Sealer::for_secret(&app.client_secret, KEY_LABEL),
                    vault_seal: Sealer::for_secret(&app.client_secret, VAULT_KEY_LABEL),
                };
                (app.provider.clone(), signing)
            })
            .collect();
        Self {
            apps,
            vault: None,
            renewals: Mutex::default(),
            now: Box::new(Utc::now),
        }
    }

    pub fn with_vault(mut self, vault: Arc<dyn SignInVault>) -> Self {
        self.vault = Some(vault);
        self
    }

    pub fn set_clock(&mut self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        self.now = Box::new(now);
    }

    fn app(&self, provider: &ProviderName) -> Result<&SignInApp, Error> {
        self.apps.get(provider).ok_or(Error::UnknownProvider)
    }

    fn vault_for(&self, provider: &ProviderName) -> Option<&Arc<dyn SignInVault>> {
        self.vault
            .as_ref()
            .filter(|_| *provider == ProviderName::HOSPITABLE)
    }

    fn renewal_lock(&self, host_id: Uuid, provider: &ProviderName) -> RenewalLock {
        let mut locks = self.renewals.lock().unwrap_or_else(PoisonError::into_inner);
        locks.retain(|_, lock| Arc::strong_count(lock) > 1);
        locks
            .entry((host_id, provider.clone()))
            .or_default()
            .clone()
    }

    fn seal_tokens(
        &self,
        app: &SignInApp,
        held: &HeldTokens,
        expires_in: i64,
    ) -> Result<SealedTokens, Error> {
        let lifetime =
            TimeDelta::seconds(expires_in.clamp(0, LONGEST_TOKEN_LIFETIME.num_seconds()));
        Ok(SealedTokens {
            sealed: app.vault_seal.close(held)?,
            access_expires_at: (expires_in > 0).then(|| (self.now)() + lifetime),
        })
    }

    async fn keep(
        &self,
        app: &SignInApp,
        host_id: Uuid,
        provider: &ProviderName,
        grant: &Grant,
        deadline: Instant,
    ) {
        let Some(vault) = self.vault_for(provider) else {
            return;
        };
        let held = HeldTokens {
            provider: provider.clone(),
            host: host_id,
            access_token: grant.access_token.clone(),
            refresh_token: grant.refresh_token.clone(),
            previous_refresh_token: String::new(),
        };
        let kept = within(deadline, async {
            let tokens = self.seal_tokens(app, &held, grant.expires_in)?;
            vault.keep(host_id, provider, &tokens).await
        })
        .await;
        if let Err(error) = kept {
            tracing::warn!(
                host = %host_id,
                provider = %provider,
                %error,
                "keep property system sign in"
            );
        }
    }

    async fn refreshed(
        &self,
        app: &SignInApp,
        provider: &ProviderName,
        held: &HeldTokens,
        deadline: Instant,
    ) -> Result<(Grant, String), Error> {
        let mut tried: Vec<&str> = Vec::new();
        for refresh_token in [&held.refresh_token, &held.previous_refresh_token] {
            if refresh_token.is_empty() || tried.contains(&refresh_token.as_str()) {
                continue;
            }
            tried.push(refresh_token);
            match app.authorizer.refresh(refresh_token, deadline).await {
                Ok(grant) => return Ok((grant, refresh_token.clone())),
                Err(error)
                    if matches!(
                        error.kind(),
                        Error::CredentialsRefused | Error::SignInExpired
                    ) => {}
                Err(error) => {
                    return Err(Error::Context(
                        format!("refresh {provider} sign in"),
                        Box::new(error),
                    ));
                }
            }
        }
        Err(Error::SignInExpired)
    }

    fn open(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        purpose: &str,
        value: &str,
    ) -> Result<Sealed, Error> {
        self.app(provider)?
            .seal
            .open::<Sealed>(value)
            .filter(|opened| {
                opened.purpose == purpose
                    && opened.provider == *provider
                    && opened.host == host_id
                    && (self.now)() < opened.expires
            })
            .ok_or(Error::SignInExpired)
    }
}

#[async_trait]
impl SignIns for SignInService {
    fn providers(&self) -> Vec<ProviderName> {
        self.apps.keys().cloned().collect()
    }

    fn start(&self, host_id: Uuid, provider: &ProviderName) -> Result<String, Error> {
        let app = self.app(provider)?;
        let state = app
            .seal
            .close(&Sealed {
                purpose: PURPOSE_STATE.to_owned(),
                provider: provider.clone(),
                host: host_id,
                expires: (self.now)() + STATE_LIFETIME,
                token: String::new(),
            })
            .map_err(|error| Error::Context("start sign in".to_owned(), Box::new(error)))?;
        Ok(app.authorizer.authorize_url(&state))
    }

    async fn finish(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        code: &str,
        state: &str,
    ) -> Result<String, Error> {
        let app = self.app(provider)?;
        self.open(host_id, provider, PURPOSE_STATE, state)?;
        if code.is_empty() || code.len() > MAX_CREDENTIAL_LENGTH {
            return Err(Error::SignInExpired);
        }
        let deadline = Instant::now() + PROVIDER_DEADLINE;
        let grant = app
            .authorizer
            .exchange(code, deadline)
            .await
            .map_err(|error| match error.kind() {
                Error::CredentialsRefused => Error::SignInExpired,
                _ => Error::Context(format!("finish {provider} sign in"), Box::new(error)),
            })?;
        self.keep(app, host_id, provider, &grant, deadline).await;
        app.seal.close(&Sealed {
            purpose: PURPOSE_PASS.to_owned(),
            provider: provider.clone(),
            host: host_id,
            expires: (self.now)() + PASS_LIFETIME,
            token: grant.access_token,
        })
    }
}

struct HostSignIn<'a> {
    app: &'a SignInApp,
    vault: &'a Arc<dyn SignInVault>,
    kept: KeptTokens,
    held: HeldTokens,
}

impl HostSignIn<'_> {
    fn fresh_at(&self, now: DateTime<Utc>) -> bool {
        self.kept
            .tokens
            .access_expires_at
            .is_none_or(|expires| now + REFRESH_BEFORE_EXPIRY < expires)
    }
}

impl SignInService {
    pub async fn kept_access_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        deadline: Instant,
    ) -> Result<Option<String>, Error> {
        let sign_in = self.host_sign_in(host_id, provider, deadline).await?;
        let now = (self.now)();
        let expires = sign_in.kept.tokens.access_expires_at;
        Ok(expires
            .is_none_or(|expires| now < expires)
            .then_some(sign_in.held.access_token))
    }

    async fn host_sign_in(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        deadline: Instant,
    ) -> Result<HostSignIn<'_>, Error> {
        let app = self.app(provider)?;
        let vault = self.vault_for(provider).ok_or(Error::SignInExpired)?;
        let kept = within(deadline, vault.kept(host_id, provider))
            .await?
            .ok_or(Error::SignInExpired)?;
        let held = app
            .vault_seal
            .open::<HeldTokens>(&kept.tokens.sealed)
            .filter(|held| {
                held.host == host_id && held.provider == *provider && !held.access_token.is_empty()
            })
            .ok_or(Error::SignInExpired)?;
        Ok(HostSignIn {
            app,
            vault,
            kept,
            held,
        })
    }

    async fn renew_once(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        deadline: Instant,
        still_needed: impl Fn(&HostSignIn<'_>) -> bool,
    ) -> Result<String, Error> {
        let sign_in = self.host_sign_in(host_id, provider, deadline).await?;
        if !still_needed(&sign_in) {
            return Ok(sign_in.held.access_token);
        }
        let lock = self.renewal_lock(host_id, provider);
        let _renewing = tokio::time::timeout_at(deadline, lock.lock())
            .await
            .map_err(|elapsed| Error::Other(elapsed.into()))?;
        let sign_in = self.host_sign_in(host_id, provider, deadline).await?;
        if !still_needed(&sign_in) {
            return Ok(sign_in.held.access_token);
        }
        self.renewed(host_id, provider, sign_in, deadline).await
    }

    async fn renewed(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        sign_in: HostSignIn<'_>,
        deadline: Instant,
    ) -> Result<String, Error> {
        let HostSignIn {
            app,
            vault,
            kept,
            held,
        } = sign_in;
        let (grant, spent) = match self.refreshed(app, provider, &held, deadline).await {
            Err(Error::SignInExpired) => {
                forget(vault.as_ref(), host_id, provider, kept.generation).await;
                return Err(Error::SignInExpired);
            }
            outcome => outcome?,
        };
        let renewed = HeldTokens {
            provider: provider.clone(),
            host: host_id,
            access_token: grant.access_token,
            refresh_token: if grant.refresh_token.is_empty() {
                spent.clone()
            } else {
                grant.refresh_token
            },
            previous_refresh_token: spent,
        };
        let tokens = self.seal_tokens(app, &renewed, grant.expires_in)?;
        save(vault.as_ref(), host_id, provider, kept.generation, &tokens).await;
        Ok(renewed.access_token)
    }
}

async fn save(
    vault: &dyn SignInVault,
    host_id: Uuid,
    provider: &ProviderName,
    generation: i64,
    tokens: &SealedTokens,
) {
    let mut last_error = None;
    for _ in 0..SAVE_ATTEMPTS {
        let saved = tokio::time::timeout(
            SAVE_DEADLINE,
            vault.replace(host_id, provider, generation, tokens),
        )
        .await
        .unwrap_or_else(|elapsed| Err(Error::Other(elapsed.into())));
        match saved {
            Ok(_) => return,
            Err(error) => last_error = Some(error),
        }
    }
    if let Some(error) = last_error {
        tracing::error!(
            host = %host_id,
            provider = %provider,
            %error,
            "keep refreshed property system sign in"
        );
    }
}

async fn forget(vault: &dyn SignInVault, host_id: Uuid, provider: &ProviderName, generation: i64) {
    let forgotten =
        tokio::time::timeout(SAVE_DEADLINE, vault.forget(host_id, provider, generation))
            .await
            .unwrap_or_else(|elapsed| Err(Error::Other(elapsed.into())));
    if let Err(error) = forgotten {
        tracing::warn!(
            host = %host_id,
            provider = %provider,
            %error,
            "forget a property system sign in that can no longer be renewed"
        );
    }
}

#[async_trait]
impl HostTokens for SignInService {
    async fn access_token(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        deadline: Instant,
    ) -> Result<String, Error> {
        self.renew_once(host_id, provider, deadline, |sign_in| {
            !sign_in.fresh_at((self.now)())
        })
        .await
    }

    async fn renew(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        refused_token: &str,
        deadline: Instant,
    ) -> Result<String, Error> {
        self.renew_once(host_id, provider, deadline, |sign_in| {
            sign_in.held.access_token == refused_token
        })
        .await
    }
}

impl PassOpener for SignInService {
    fn handles(&self, provider: &ProviderName) -> bool {
        *provider == ProviderName::HOSPITABLE
    }

    fn token(&self, host_id: Uuid, provider: &ProviderName, pass: &str) -> Result<String, Error> {
        self.open(host_id, provider, PURPOSE_PASS, pass)
            .map(|opened| opened.token)
    }
}

pub fn apps_from_lookup(lookup: impl Fn(&str) -> String) -> Result<Vec<App>, ConfigError> {
    let web = lookup("APP_WEB_URL");
    let web = web.trim().trim_end_matches('/');
    let id = lookup("HOSPITABLE_CLIENT_ID").trim().to_owned();
    let secret = lookup("HOSPITABLE_CLIENT_SECRET").trim().to_owned();
    if id.is_empty() && secret.is_empty() {
        return Ok(Vec::new());
    }
    if id.is_empty() || secret.is_empty() {
        return Err(ConfigError::HalfConfigured("HOSPITABLE".to_owned()));
    }
    if !safe_web_address(web) {
        return Err(ConfigError::UnsafeWebAddress);
    }
    let source = Arc::new(HospitableSource::new(id, secret.clone()));
    Ok(vec![App {
        provider: ProviderName::HOSPITABLE,
        client_secret: secret,
        authorizer: source.clone(),
        source: Some(source.clone()),
        quoter: Some(source),
    }])
}

pub(in crate::third_party_integrations) fn safe_web_address(address: &str) -> bool {
    let Some((scheme, rest)) = address.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() || host.contains('\\') || Url::parse(address).is_err() {
        return false;
    }
    let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
    scheme.eq_ignore_ascii_case("https")
        || (scheme.eq_ignore_ascii_case("http") && name == "localhost")
}

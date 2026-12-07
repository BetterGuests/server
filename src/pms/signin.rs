use std::collections::HashMap;
use std::sync::Arc;

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use async_trait::async_trait;
use base64::alphabet;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use base64::engine::{DecodePaddingMode, Engine};
use chrono::{DateTime, TimeDelta, Utc};
use hmac::{Hmac, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use tokio::time::Instant;
use url::Url;
use uuid::Uuid;

use super::{
    Authorizer, Error, HospitableSource, MAX_CREDENTIAL_LENGTH, OwnerRezSource, PROVIDER_DEADLINE,
    PassOpener, ProviderName, SignIns, Source,
};
use crate::web;

const STATE_LIFETIME: TimeDelta = TimeDelta::minutes(15);
const PASS_LIFETIME: TimeDelta = TimeDelta::hours(1);
const WEB_RETURN_PATH: &str = "/hosting/connect/";
const KEY_LABEL: &[u8] = b"better-guests property system sign in";
const NONCE_BYTES: usize = 12;
const SIGN_IN_PROVIDERS: [ProviderName; 2] = [ProviderName::HOSPITABLE, ProviderName::OWNERREZ];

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

struct Sealer {
    cipher: Aes256Gcm,
}

impl Sealer {
    fn for_secret(secret: &str) -> Self {
        let mut derived =
            <Hmac<Sha256> as Mac>::new_from_slice(secret.as_bytes()).expect("HMAC key");
        derived.update(KEY_LABEL);
        let key = derived.finalize().into_bytes();
        Self {
            cipher: Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key)),
        }
    }

    fn close(&self, content: &Sealed) -> Result<String, Error> {
        let plain = serde_json::to_vec(content).map_err(|error| Error::Other(error.into()))?;
        let nonce: [u8; NONCE_BYTES] = rand::random();
        let sealed = self
            .cipher
            .encrypt(Nonce::from_slice(&nonce), plain.as_slice())
            .map_err(|error| Error::Other(error.to_string().into()))?;
        Ok(URL_BASE64.encode([nonce.as_slice(), &sealed].concat()))
    }

    fn open(&self, value: &str) -> Option<Sealed> {
        let data = URL_BASE64.decode(value.replace(['\r', '\n'], "")).ok()?;
        let (nonce, sealed) = data.split_at_checked(NONCE_BYTES)?;
        let plain = self.cipher.decrypt(Nonce::from_slice(nonce), sealed).ok()?;
        serde_json::from_slice(&plain).ok()
    }
}

struct SignInApp {
    authorizer: Arc<dyn Authorizer>,
    seal: Sealer,
}

pub struct SignInService {
    apps: HashMap<ProviderName, SignInApp>,
    now: Box<dyn Fn() -> DateTime<Utc> + Send + Sync>,
}

impl SignInService {
    pub fn new(apps: &[App]) -> Self {
        let apps = apps
            .iter()
            .map(|app| {
                let signing = SignInApp {
                    authorizer: app.authorizer.clone(),
                    seal: Sealer::for_secret(&app.client_secret),
                };
                (app.provider.clone(), signing)
            })
            .collect();
        Self {
            apps,
            now: Box::new(Utc::now),
        }
    }

    pub fn set_clock(&mut self, now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static) {
        self.now = Box::new(now);
    }

    fn app(&self, provider: &ProviderName) -> Result<&SignInApp, Error> {
        self.apps.get(provider).ok_or(Error::UnknownProvider)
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
            .open(value)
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
        SIGN_IN_PROVIDERS
            .into_iter()
            .filter(|known| self.apps.contains_key(known))
            .collect()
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
        let token = app
            .authorizer
            .exchange(code, deadline)
            .await
            .map_err(|error| match error.kind() {
                Error::CredentialsRefused => Error::SignInExpired,
                _ => Error::Context(format!("finish {provider} sign in"), Box::new(error)),
            })?;
        app.seal.close(&Sealed {
            purpose: PURPOSE_PASS.to_owned(),
            provider: provider.clone(),
            host: host_id,
            expires: (self.now)() + PASS_LIFETIME,
            token,
        })
    }
}

impl PassOpener for SignInService {
    fn handles(&self, provider: &ProviderName) -> bool {
        SIGN_IN_PROVIDERS.contains(provider)
    }

    fn token(&self, host_id: Uuid, provider: &ProviderName, pass: &str) -> Result<String, Error> {
        self.open(host_id, provider, PURPOSE_PASS, pass)
            .map(|opened| opened.token)
    }
}

pub fn apps_from_lookup(lookup: impl Fn(&str) -> String) -> Result<Vec<App>, ConfigError> {
    let web = lookup("APP_WEB_URL");
    let web = web.trim().trim_end_matches('/');
    let mut apps = Vec::new();
    for known in SIGN_IN_PROVIDERS {
        let prefix = known.as_str().to_ascii_uppercase();
        let id = lookup(&format!("{prefix}_CLIENT_ID")).trim().to_owned();
        let secret = lookup(&format!("{prefix}_CLIENT_SECRET")).trim().to_owned();
        if id.is_empty() && secret.is_empty() {
            continue;
        }
        if id.is_empty() || secret.is_empty() {
            return Err(ConfigError::HalfConfigured(prefix));
        }
        if !safe_web_address(web) {
            return Err(ConfigError::UnsafeWebAddress);
        }
        let (authorizer, source): (Arc<dyn Authorizer>, Arc<dyn Source>) =
            if known == ProviderName::HOSPITABLE {
                let source = Arc::new(HospitableSource::new(id, secret.clone()));
                (source.clone(), source)
            } else {
                let redirect = format!("{web}{WEB_RETURN_PATH}{known}");
                let source = Arc::new(OwnerRezSource::new(id, secret.clone(), redirect));
                (source.clone(), source)
            };
        apps.push(App {
            provider: known,
            client_secret: secret,
            authorizer,
            source: Some(source),
        });
    }
    Ok(apps)
}

pub(super) fn safe_web_address(address: &str) -> bool {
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

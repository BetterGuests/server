use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use jsonwebtoken::jwk::{Jwk, JwkSet};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use serde::Deserialize;
use tokio::sync::Mutex;

use super::BoxError;

const KEYS_FRESH_FOR: Duration = Duration::from_secs(60 * 60);
const KEYS_STALE_LIMIT: Duration = Duration::from_secs(24 * 60 * 60);
const KEY_RETRY_INTERVAL: Duration = Duration::from_secs(10);
const KEY_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const CLOCK_LEEWAY_SECONDS: u64 = 5;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClerkIdentity {
    pub user_id: String,
    pub original_user_id: String,
}

#[derive(Clone)]
pub struct ClerkConfig {
    pub secret_key: String,
}

impl ClerkConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|key| std::env::var(key).unwrap_or_default())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> anyhow::Result<Self> {
        let secret_key = lookup("CLERK_SECRET_KEY").trim().to_owned();
        anyhow::ensure!(!secret_key.is_empty(), "CLERK_SECRET_KEY is required");
        Ok(Self { secret_key })
    }
}

#[async_trait]
pub trait TokenVerifier: Send + Sync {
    async fn verify(&self, token: &str) -> Result<ClerkIdentity, BoxError>;
}

#[async_trait]
pub(super) trait KeySource: Send + Sync {
    async fn fetch(&self) -> Result<JwkSet, String>;
}

struct ClerkKeys {
    client: reqwest::Client,
    secret_key: String,
}

#[async_trait]
impl KeySource for ClerkKeys {
    async fn fetch(&self) -> Result<JwkSet, String> {
        let response = self
            .client
            .get(format!("{}/jwks", super::clerk::API_URL))
            .bearer_auth(&self.secret_key)
            .timeout(KEY_FETCH_TIMEOUT)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| error.to_string())?;
        response.json().await.map_err(|error| error.to_string())
    }
}

#[derive(Default)]
struct Cached {
    known: HashMap<String, Jwk>,
    fetched_at: Option<Instant>,
    attempted_at: Option<Instant>,
    failure: Option<String>,
}

struct KeyCache {
    source: Arc<dyn KeySource>,
    cached: Mutex<Cached>,
}

impl KeyCache {
    async fn key(&self, key_id: &str, now: Instant) -> Result<Jwk, BoxError> {
        let mut cached = self.cached.lock().await;
        let age = |at: Option<Instant>| at.map(|at| now.saturating_duration_since(at));
        let fresh = age(cached.fetched_at).is_some_and(|age| age < KEYS_FRESH_FOR);
        let may_retry = age(cached.attempted_at).is_none_or(|age| age >= KEY_RETRY_INTERVAL);
        if (!cached.known.contains_key(key_id) || !fresh) && may_retry {
            cached.attempted_at = Some(now);
            match self.source.fetch().await {
                Ok(set) => {
                    cached.failure = None;
                    cached.known = set
                        .keys
                        .into_iter()
                        .filter_map(|key| Some((key.common.key_id.clone()?, key)))
                        .collect();
                    cached.fetched_at = Some(now);
                }
                Err(error) => cached.failure = Some(error),
            }
        }
        let usable = age(cached.fetched_at).is_some_and(|age| age < KEYS_STALE_LIMIT);
        if let Some(key) = cached.known.get(key_id).filter(|_| usable) {
            return Ok(key.clone());
        }
        match &cached.failure {
            Some(failure) => Err(format!("fetch clerk signing keys: {failure}").into()),
            None => Err("unknown clerk signing key".into()),
        }
    }
}

pub struct ClerkTokenVerifier {
    keys: KeyCache,
}

#[derive(Deserialize)]
struct Claims {
    #[serde(default)]
    iss: String,
    #[serde(default)]
    sub: String,
    #[serde(default, rename = "userId")]
    user_id: String,
}

impl ClerkTokenVerifier {
    pub fn new(config: &ClerkConfig) -> anyhow::Result<Self> {
        anyhow::ensure!(
            !config.secret_key.is_empty(),
            "clerk secret key is required"
        );
        Ok(Self::with_source(Arc::new(ClerkKeys {
            client: reqwest::Client::new(),
            secret_key: config.secret_key.clone(),
        })))
    }

    fn with_source(source: Arc<dyn KeySource>) -> Self {
        Self {
            keys: KeyCache {
                source,
                cached: Mutex::default(),
            },
        }
    }
}

#[async_trait]
impl TokenVerifier for ClerkTokenVerifier {
    async fn verify(&self, token: &str) -> Result<ClerkIdentity, BoxError> {
        let header = jsonwebtoken::decode_header(token)?;
        let key_id = header.kid.ok_or("missing jwt kid header claim")?;
        let key = self.keys.key(&key_id, Instant::now()).await?;
        verify_with(token, &key)
    }
}

fn verify_with(token: &str, key: &Jwk) -> Result<ClerkIdentity, BoxError> {
    let algorithm = key
        .common
        .key_algorithm
        .and_then(|algorithm| algorithm.to_string().parse::<Algorithm>().ok())
        .ok_or("invalid signing algorithm")?;
    let mut validation = Validation::new(algorithm);
    validation.leeway = CLOCK_LEEWAY_SECONDS;
    validation.validate_aud = false;
    validation.validate_nbf = true;
    validation.required_spec_claims.clear();
    let claims =
        jsonwebtoken::decode::<Claims>(token, &DecodingKey::from_jwk(key)?, &validation)?.claims;
    if !claims.iss.starts_with("https://clerk.") && !claims.iss.contains(".clerk.accounts") {
        return Err(format!("invalid issuer {}", claims.iss).into());
    }
    let original_user_id = if claims.user_id == claims.sub {
        String::new()
    } else {
        claims.user_id
    };
    Ok(ClerkIdentity {
        user_id: claims.sub,
        original_user_id,
    })
}

#[cfg(test)]
mod tests;

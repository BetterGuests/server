use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use rand::TryRngCore;
use rand::rngs::OsRng;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use super::go_url::{GoUrl, path_unescape};
use super::{
    ACCESS_PREFIX, AuthorizeRequest, Client, CodeRecord, Connection, Error, Store, TokenRecord,
    Tokens,
};
use crate::auth::{AgentTokens, BoxError};

const REFRESH_PREFIX: &str = "bgrt_";
const ACCESS_TTL: Duration = Duration::from_secs(60 * 60);
const REFRESH_TTL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const CODE_TTL: Duration = Duration::from_secs(5 * 60);
const MAX_CLIENT_NAME_BYTES: usize = 100;
const MAX_REDIRECT_URIS: usize = 5;

type Clock = Box<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct AgentOAuthService {
    store: Arc<dyn Store>,
    now: Clock,
}

impl AgentOAuthService {
    pub fn new(store: Arc<dyn Store>) -> Self {
        Self::with_clock(store, Utc::now)
    }

    pub fn with_clock(
        store: Arc<dyn Store>,
        now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        Self {
            store,
            now: Box::new(now),
        }
    }

    pub async fn register_client(
        &self,
        name: &str,
        redirect_uris: Vec<String>,
    ) -> Result<Client, Error> {
        let name = name.trim();
        if name.is_empty()
            || name.len() > MAX_CLIENT_NAME_BYTES
            || redirect_uris.is_empty()
            || redirect_uris.len() > MAX_REDIRECT_URIS
            || !redirect_uris.iter().all(|uri| valid_redirect_uri(uri))
        {
            return Err(Error::InvalidRequest);
        }
        let client = Client {
            id: format!("bgc_{}", random_string::<16>()),
            name: name.to_owned(),
            redirect_uris,
        };
        self.store.create_client(&client).await?;
        Ok(client)
    }

    pub async fn validate(&self, request: &AuthorizeRequest) -> Result<Client, Error> {
        let client = self
            .store
            .client(&request.client_id)
            .await
            .map_err(|_| Error::InvalidClient)?;
        if !client.redirect_uris.contains(&request.redirect_uri) {
            return Err(Error::InvalidRequest);
        }
        if request.response_type != "code"
            || request.code_challenge_method != "S256"
            || !(43..=128).contains(&request.code_challenge.len())
        {
            return Err(Error::InvalidRequest);
        }
        Ok(client)
    }

    pub async fn approve(
        &self,
        account_id: Uuid,
        request: &AuthorizeRequest,
    ) -> Result<String, Error> {
        self.validate(request).await?;
        let code = random_string::<32>();
        self.store
            .save_code(&CodeRecord {
                hash: hash(&code),
                client_id: request.client_id.clone(),
                account_id,
                redirect_uri: request.redirect_uri.clone(),
                code_challenge: request.code_challenge.clone(),
                family_id: Uuid::new_v4(),
                expires_at: (self.now)() + CODE_TTL,
            })
            .await?;
        Ok(code)
    }

    pub async fn exchange_code(
        &self,
        client_id: &str,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
    ) -> Result<Tokens, Error> {
        let record = self
            .store
            .consume_code(&hash(code), (self.now)())
            .await
            .map_err(|_| Error::InvalidGrant)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let proven = bool::from(challenge.as_bytes().ct_eq(record.code_challenge.as_bytes()));
        if record.client_id != client_id
            || record.redirect_uri != redirect_uri
            || !(43..=128).contains(&verifier.len())
            || !proven
        {
            return Err(Error::InvalidGrant);
        }
        self.issue(client_id, record.account_id, record.family_id)
            .await
    }

    pub async fn refresh(&self, client_id: &str, refresh_token: &str) -> Result<Tokens, Error> {
        if !refresh_token.starts_with(REFRESH_PREFIX) {
            return Err(Error::InvalidGrant);
        }
        let consumed = self
            .store
            .consume_refresh(&hash(refresh_token), (self.now)())
            .await;
        let Ok(record) = consumed else {
            let _ = self
                .store
                .revoke_family_of(&hash(refresh_token), (self.now)())
                .await;
            return Err(Error::InvalidGrant);
        };
        if record.client_id != client_id {
            return Err(Error::InvalidGrant);
        }
        self.issue(client_id, record.account_id, record.family_id)
            .await
    }

    async fn issue(
        &self,
        client_id: &str,
        account_id: Uuid,
        family_id: Uuid,
    ) -> Result<Tokens, Error> {
        let access = format!("{ACCESS_PREFIX}{}", random_string::<32>());
        let refresh = format!("{REFRESH_PREFIX}{}", random_string::<32>());
        let now = (self.now)();
        for (secret, kind, lifetime) in [
            (&access, "access", ACCESS_TTL),
            (&refresh, "refresh", REFRESH_TTL),
        ] {
            self.store
                .save_token(&TokenRecord {
                    hash: hash(secret),
                    kind: kind.to_owned(),
                    client_id: client_id.to_owned(),
                    account_id,
                    family_id,
                    expires_at: now + lifetime,
                })
                .await?;
        }
        Ok(Tokens {
            access_token: access,
            refresh_token: refresh,
            expires_in: ACCESS_TTL.as_secs() as i64,
        })
    }

    pub async fn account_for_token(&self, token: &str) -> Result<Uuid, Error> {
        if !token.starts_with(ACCESS_PREFIX) {
            return Err(Error::InvalidToken);
        }
        let record = match self.store.token(&hash(token), (self.now)()).await {
            Ok(record) if record.kind == "access" => record,
            _ => return Err(Error::InvalidToken),
        };
        if let Err(error) = self.store.touch(&hash(token), (self.now)()).await {
            tracing::warn!(%error, "record agent token use");
        }
        Ok(record.account_id)
    }

    pub async fn connections(&self, account_id: Uuid) -> Result<Vec<Connection>, Error> {
        self.store.connections(account_id, (self.now)()).await
    }

    pub async fn disconnect(&self, account_id: Uuid, client_id: &str) -> Result<(), Error> {
        self.store
            .revoke_client(account_id, client_id, (self.now)())
            .await
    }

    pub async fn forget_account(&self, account_id: Uuid) -> Result<(), Error> {
        self.store.delete_account(account_id).await
    }
}

#[async_trait]
impl AgentTokens for AgentOAuthService {
    async fn account_for_token(&self, token: &str) -> Result<Uuid, BoxError> {
        Ok(AgentOAuthService::account_for_token(self, token).await?)
    }
}

fn valid_redirect_uri(raw: &str) -> bool {
    let Some(url) = GoUrl::parse(raw) else {
        return false;
    };
    if !url.fragment.is_empty() || url.has_user || url.host.is_empty() {
        return false;
    }
    match url.scheme.as_str() {
        "https" => true,
        "http" => matches!(url.hostname(), b"localhost" | b"127.0.0.1"),
        _ => false,
    }
}

pub fn allowed_for_agent(method: &str, path: &str) -> bool {
    let path = path_unescape(path);
    match method {
        "GET" if path == "/api/v1/listings/search" || path == "/api/v1/bookings" => true,
        "POST" => path == "/api/v1/bookings",
        "GET" => {
            if let Some(rest) = path.strip_prefix("/api/v1/listings/") {
                let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
                !id.is_empty() && (tail.is_empty() || tail == "quote")
            } else if let Some(id) = path.strip_prefix("/api/v1/bookings/") {
                !id.is_empty() && !id.contains('/')
            } else {
                false
            }
        }
        _ => false,
    }
}

fn hash(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

fn random_string<const N: usize>() -> String {
    let mut bytes = [0u8; N];
    OsRng
        .try_fill_bytes(&mut bytes)
        .expect("the operating system provides randomness");
    URL_SAFE_NO_PAD.encode(bytes)
}

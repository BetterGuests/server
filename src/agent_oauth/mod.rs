pub(crate) mod go_json;
pub(crate) mod go_url;
mod http;
mod service;
mod store;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

pub use http::{
    OAuthServer, authorize, connections, consent, describe, disconnect, protected_resource,
    register, server_metadata, token,
};
pub use service::{AgentOAuthService, allowed_for_agent};
pub use store::PostgresOAuthStore;

pub const SCOPE: &str = "stays";
pub const ACCESS_PREFIX: &str = "bgat_";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Client {
    pub id: String,
    pub name: String,
    pub redirect_uris: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodeRecord {
    pub hash: String,
    pub client_id: String,
    pub account_id: Uuid,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub family_id: Uuid,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRecord {
    pub hash: String,
    pub kind: String,
    pub client_id: String,
    pub account_id: Uuid,
    pub family_id: Uuid,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub client_id: String,
    pub name: String,
    pub last_used_at: Option<DateTime<Utc>>,
    pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthorizeRequest {
    pub client_id: String,
    pub redirect_uri: String,
    pub code_challenge: String,
    pub code_challenge_method: String,
    pub response_type: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: i64,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("unknown client")]
    InvalidClient,
    #[error("invalid request")]
    InvalidRequest,
    #[error("invalid or expired grant")]
    InvalidGrant,
    #[error("invalid token")]
    InvalidToken,
    #[error("not found")]
    NotFound,
    #[error("{0}: {1}")]
    Database(&'static str, sqlx::Error),
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn create_client(&self, client: &Client) -> Result<(), Error>;
    async fn client(&self, id: &str) -> Result<Client, Error>;
    async fn save_code(&self, code: &CodeRecord) -> Result<(), Error>;
    async fn consume_code(&self, hash: &str, now: DateTime<Utc>) -> Result<CodeRecord, Error>;
    async fn save_token(&self, token: &TokenRecord) -> Result<(), Error>;
    async fn token(&self, hash: &str, now: DateTime<Utc>) -> Result<TokenRecord, Error>;
    async fn consume_refresh(&self, hash: &str, now: DateTime<Utc>) -> Result<TokenRecord, Error>;
    async fn revoke_family_of(&self, hash: &str, now: DateTime<Utc>) -> Result<(), Error>;
    async fn touch(&self, hash: &str, now: DateTime<Utc>) -> Result<(), Error>;
    async fn connections(
        &self,
        account_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<Vec<Connection>, Error>;
    async fn revoke_client(
        &self,
        account_id: Uuid,
        client_id: &str,
        now: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn delete_account(&self, account_id: Uuid) -> Result<(), Error>;
}

#[cfg(test)]
mod tests;

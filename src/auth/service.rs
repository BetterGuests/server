use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;

use super::{BoxError, TokenVerifier};
use crate::accounts::{AccountService, Identity};

const AGENT_TOKEN_PREFIX: &str = "bgat_";

#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    #[error("authentication required{0}")]
    Unauthenticated(String),
    #[error("your account is suspended")]
    Banned,
    #[error("{0}")]
    Internal(String),
}

fn unauthenticated() -> AuthError {
    AuthError::Unauthenticated(String::new())
}

#[async_trait]
pub trait AccountProvisioner: Send + Sync {
    async fn ensure_account(&self, identity: &Identity) -> Result<Uuid, BoxError>;
}

#[async_trait]
impl AccountProvisioner for AccountService {
    async fn ensure_account(&self, identity: &Identity) -> Result<Uuid, BoxError> {
        Ok(AccountService::ensure_account(self, identity).await?)
    }
}

#[async_trait]
pub trait AgentTokens: Send + Sync {
    async fn account_for_token(&self, token: &str) -> Result<Uuid, BoxError>;
}

#[async_trait]
pub trait BanChecker: Send + Sync {
    async fn is_banned(&self, account_id: Uuid) -> Result<bool, BoxError>;
}

#[async_trait]
pub trait DeletionChecker: Send + Sync {
    async fn is_deleted(&self, account_id: Uuid) -> Result<bool, BoxError>;
}

pub struct AuthService {
    verifier: Arc<dyn TokenVerifier>,
    provisioner: Arc<dyn AccountProvisioner>,
    agents: Option<Arc<dyn AgentTokens>>,
    bans: Option<Arc<dyn BanChecker>>,
    deletions: Option<Arc<dyn DeletionChecker>>,
}

impl AuthService {
    pub fn new(verifier: Arc<dyn TokenVerifier>, provisioner: Arc<dyn AccountProvisioner>) -> Self {
        Self {
            verifier,
            provisioner,
            agents: None,
            bans: None,
            deletions: None,
        }
    }

    pub fn with_bans(mut self, bans: Arc<dyn BanChecker>) -> Self {
        self.bans = Some(bans);
        self
    }

    pub fn with_deletions(mut self, deletions: Arc<dyn DeletionChecker>) -> Self {
        self.deletions = Some(deletions);
        self
    }

    pub fn with_agent_tokens(mut self, agents: Arc<dyn AgentTokens>) -> Self {
        self.agents = Some(agents);
        self
    }

    pub async fn authenticate(&self, authorization: &str) -> Result<Uuid, AuthError> {
        let token = bearer_token(authorization).ok_or_else(unauthenticated)?;
        let account_id = if token.starts_with(AGENT_TOKEN_PREFIX) {
            self.agent_account(token).await?
        } else {
            self.member_account(token).await?
        };
        self.refuse_deleted(account_id).await?;
        self.refuse_banned(account_id).await?;
        Ok(account_id)
    }

    async fn agent_account(&self, token: &str) -> Result<Uuid, AuthError> {
        let agents = self.agents.as_ref().ok_or_else(unauthenticated)?;
        agents
            .account_for_token(token)
            .await
            .map_err(|_| unauthenticated())
    }

    async fn member_account(&self, token: &str) -> Result<Uuid, AuthError> {
        let identity = self
            .verifier
            .verify(token)
            .await
            .map_err(|error| AuthError::Unauthenticated(format!(": {error}")))?;
        if identity.user_id.is_empty() {
            return Err(unauthenticated());
        }
        self.provisioner
            .ensure_account(&Identity {
                clerk_user_id: identity.user_id,
                original_clerk_user_id: identity.original_user_id,
            })
            .await
            .map_err(|error| AuthError::Internal(format!("provision account: {error}")))
    }

    async fn refuse_deleted(&self, account_id: Uuid) -> Result<(), AuthError> {
        let Some(deletions) = &self.deletions else {
            return Ok(());
        };
        let deleted = deletions
            .is_deleted(account_id)
            .await
            .map_err(|error| AuthError::Internal(format!("check account deletion: {error}")))?;
        if deleted {
            return Err(AuthError::Unauthenticated(
                ": the account was deleted".into(),
            ));
        }
        Ok(())
    }

    async fn refuse_banned(&self, account_id: Uuid) -> Result<(), AuthError> {
        let Some(bans) = &self.bans else {
            return Ok(());
        };
        let banned = bans
            .is_banned(account_id)
            .await
            .map_err(|error| AuthError::Internal(format!("check ban: {error}")))?;
        if banned {
            return Err(AuthError::Banned);
        }
        Ok(())
    }
}

pub fn is_agent_token(authorization: &str) -> bool {
    bearer_token(authorization).is_some_and(|token| token.starts_with(AGENT_TOKEN_PREFIX))
}

fn bearer_token(authorization: &str) -> Option<&str> {
    let (scheme, token) = authorization.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

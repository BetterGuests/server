mod store;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use uuid::Uuid;

pub use store::PostgresAccountStore;

const CLERK_NAMESPACE: Uuid = Uuid::from_u128(0x4bf672a5_58a7_4f37_8903_731e3d495c74);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Identity {
    pub clerk_user_id: String,
    pub original_clerk_user_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub id: Uuid,
    pub clerk_user_id: String,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("clerk user ID is required")]
    InvalidClerkUserId,
    #[error("sign-up belongs to another account")]
    SignUpTaken,
    #[error("ensure account: {0}")]
    Database(#[from] sqlx::Error),
    #[error("ensure account: {0}")]
    Other(String),
}

#[async_trait]
pub trait AccountStore: Send + Sync {
    async fn ensure(&self, account: &Account) -> Result<(), Error>;
}

#[async_trait]
pub trait NameStore: Send + Sync {
    async fn remember(
        &self,
        account_id: Uuid,
        display_name: &str,
        avatar_url: &str,
    ) -> Result<(), Error>;
}

pub struct AccountService {
    store: Arc<dyn AccountStore>,
    ensured: Mutex<HashSet<Uuid>>,
}

impl AccountService {
    pub fn new(store: Arc<dyn AccountStore>) -> Self {
        Self {
            store,
            ensured: Mutex::default(),
        }
    }

    pub async fn ensure_account(&self, identity: &Identity) -> Result<Uuid, Error> {
        if identity.clerk_user_id.is_empty() {
            return Err(Error::InvalidClerkUserId);
        }
        let first = if identity.original_clerk_user_id.is_empty() {
            &identity.clerk_user_id
        } else {
            &identity.original_clerk_user_id
        };
        let account = Account {
            id: deterministic_id(first),
            clerk_user_id: identity.clerk_user_id.clone(),
        };
        let known = self
            .ensured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&account.id);
        if known {
            return Ok(account.id);
        }
        self.store.ensure(&account).await?;
        self.ensured
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(account.id);
        Ok(account.id)
    }
}

pub fn deterministic_id(clerk_user_id: &str) -> Uuid {
    if clerk_user_id.is_empty() {
        return Uuid::nil();
    }
    Uuid::new_v5(&CLERK_NAMESPACE, clerk_user_id.as_bytes())
}

#[cfg(test)]
mod tests;

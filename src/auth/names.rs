use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use uuid::Uuid;

use super::clerk::ClerkError;
use super::{AccountProvisioner, BoxError, ClerkUsers, PublicProfile};
use crate::accounts::{Identity, NameStore};
use crate::contact_info;

const NAME_LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);
const NAME_MISSING_RETRY: Duration = Duration::from_secs(60);
const NAME_REFRESH_INTERVAL: Duration = Duration::from_secs(10 * 60);

#[async_trait]
pub trait NameFetcher: Send + Sync {
    async fn public_profile(&self, clerk_user_id: &str) -> Result<PublicProfile, ClerkError>;
}

#[async_trait]
impl NameFetcher for ClerkUsers {
    async fn public_profile(&self, clerk_user_id: &str) -> Result<PublicProfile, ClerkError> {
        ClerkUsers::public_profile(self, clerk_user_id).await
    }
}

type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

struct Lookups {
    fetcher: Arc<dyn NameFetcher>,
    names: Arc<dyn NameStore>,
    now: Clock,
    next: Mutex<HashMap<Uuid, Instant>>,
}

impl Lookups {
    fn claim(&self, account_id: Uuid) -> bool {
        let now = (self.now)();
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        if next.get(&account_id).is_some_and(|due| now < *due) {
            return false;
        }
        next.insert(account_id, now + NAME_REFRESH_INTERVAL);
        true
    }

    fn retry_at(&self, account_id: Uuid, due: Option<Instant>) {
        let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
        match due {
            Some(due) => next.insert(account_id, due),
            None => next.remove(&account_id),
        };
    }

    async fn remember(&self, account_id: Uuid, clerk_user_id: &str) {
        let found = tokio::time::timeout(
            NAME_LOOKUP_TIMEOUT,
            self.fetcher.public_profile(clerk_user_id),
        )
        .await
        .unwrap_or_else(|elapsed| Err(ClerkError::Api(elapsed.into())));
        let profile = match found {
            Ok(profile) => profile,
            Err(ClerkError::NoDisplayName) => {
                self.retry_at(account_id, Some((self.now)() + NAME_MISSING_RETRY));
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "Look up account name");
                self.retry_at(account_id, None);
                return;
            }
        };
        if contact_info::found_in_name(&profile.display_name) {
            tracing::warn!(%account_id, "Account name holds contact details");
            return;
        }
        let stored = self
            .names
            .remember(account_id, &profile.display_name, &profile.avatar_url)
            .await;
        if let Err(error) = stored {
            tracing::warn!(%error, "Store account name");
            self.retry_at(account_id, None);
        }
    }
}

pub struct NamingProvisioner {
    inner: Arc<dyn AccountProvisioner>,
    lookups: Arc<Lookups>,
}

impl NamingProvisioner {
    pub fn new(
        inner: Arc<dyn AccountProvisioner>,
        fetcher: Arc<dyn NameFetcher>,
        names: Arc<dyn NameStore>,
    ) -> Self {
        Self::with_clock(inner, fetcher, names, Arc::new(Instant::now))
    }

    fn with_clock(
        inner: Arc<dyn AccountProvisioner>,
        fetcher: Arc<dyn NameFetcher>,
        names: Arc<dyn NameStore>,
        now: Clock,
    ) -> Self {
        Self {
            inner,
            lookups: Arc::new(Lookups {
                fetcher,
                names,
                now,
                next: Mutex::default(),
            }),
        }
    }
}

#[async_trait]
impl AccountProvisioner for NamingProvisioner {
    async fn ensure_account(&self, identity: &Identity) -> Result<Uuid, BoxError> {
        let account_id = self.inner.ensure_account(identity).await?;
        if self.lookups.claim(account_id) {
            let lookups = self.lookups.clone();
            let clerk_user_id = identity.clerk_user_id.clone();
            tokio::spawn(async move { lookups.remember(account_id, &clerk_user_id).await });
        }
        Ok(account_id)
    }
}

#[cfg(test)]
mod tests;

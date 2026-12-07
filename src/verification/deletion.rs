use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{Error, RedactionMarker};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestedDeletion {
    pub id: Uuid,
    pub held: bool,
}

#[async_trait]
pub trait DeletionStore: RedactionMarker {
    async fn request_deletion(&self, account_id: Uuid) -> Result<Vec<RequestedDeletion>, Error>;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeletionResult {
    pub deleted: usize,
    pub waiting: usize,
    pub retrying: usize,
}

#[async_trait]
pub trait IdDeleter: Send + Sync {
    async fn delete_id_data(&self, account_id: Uuid) -> Result<DeletionResult, Error>;
}

pub struct DeletionService {
    store: Arc<dyn DeletionStore>,
}

impl DeletionService {
    pub fn new(store: Arc<dyn DeletionStore>) -> Self {
        Self { store }
    }
}

#[async_trait]
impl IdDeleter for DeletionService {
    async fn delete_id_data(&self, account_id: Uuid) -> Result<DeletionResult, Error> {
        let requested = self.store.request_deletion(account_id).await?;
        let mut result = DeletionResult::default();
        for item in requested {
            if item.held {
                result.waiting += 1;
                continue;
            }
            if let Err(error) = self.store.mark_redacted(item.id).await {
                result.retrying += 1;
                tracing::error!(verification_id = %item.id, %error, "Requested ID deletion not recorded and will retry");
                continue;
            }
            result.deleted += 1;
        }
        Ok(result)
    }
}

use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::super::*;
use crate::auth::BoxError;

#[derive(Default)]
pub struct StoreStub {
    pub owner: Uuid,
    pub missing_listing: bool,
    pub saved: Mutex<Vec<Proof>>,
    pub save_pending: bool,
    pub admin: bool,
    pub items: Vec<ReviewItem>,
    pub decided: Mutex<(String, String)>,
}

#[async_trait]
impl Store for StoreStub {
    async fn listing_host(&self, _: Uuid, _: Uuid) -> Result<Uuid, Error> {
        if self.missing_listing {
            return Err(Error::ListingNotFound);
        }
        Ok(self.owner)
    }

    async fn save(&self, proof: &Proof) -> Result<(), Error> {
        self.saved.lock().unwrap().push(proof.clone());
        if self.save_pending {
            return Err(Error::ProofPending);
        }
        Ok(())
    }

    async fn latest(&self, _: Uuid, _: Uuid) -> Result<Option<Proof>, Error> {
        Ok(None)
    }

    async fn is_admin(&self, _: Uuid) -> Result<bool, Error> {
        Ok(self.admin)
    }

    async fn list_submitted(&self, _: Uuid) -> Result<Vec<ReviewItem>, Error> {
        Ok(self.items.clone())
    }

    async fn list_approved(&self, _: Uuid) -> Result<Vec<ReviewItem>, Error> {
        Ok(self.items.clone())
    }

    async fn list_rejected(&self, _: Uuid) -> Result<Vec<ReviewItem>, Error> {
        Ok(self.items.clone())
    }

    async fn decide(
        &self,
        _: Uuid,
        _: Uuid,
        status: &'static str,
        reason: &str,
        _: DateTime<Utc>,
    ) -> Result<(), Error> {
        *self.decided.lock().unwrap() = (status.to_owned(), reason.to_owned());
        Ok(())
    }

    async fn revoke(&self, _: Uuid, _: Uuid, _: &str, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }

    async fn overturn(&self, _: Uuid, _: Uuid, _: &str, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }

    async fn erase(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }
}

#[derive(Default)]
pub struct ObjectsStub {
    pub info: ObjectInfo,
    pub missing: bool,
    pub removed: Mutex<Vec<String>>,
    pub copies: Mutex<Vec<(String, String)>>,
}

impl ObjectsStub {
    pub fn holding(size: i64, content_type: &str) -> Self {
        Self {
            info: ObjectInfo {
                size,
                content_type: content_type.to_owned(),
            },
            ..Self::default()
        }
    }
}

#[async_trait]
impl ObjectStore for ObjectsStub {
    async fn presign_upload(
        &self,
        key: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> Result<String, BoxError> {
        Ok(format!("https://storage.test/upload/{key}"))
    }

    async fn presign_download(&self, key: &str, _: Duration) -> Result<String, BoxError> {
        Ok(format!("https://storage.test/download/{key}"))
    }

    async fn stat(&self, _: &str) -> Result<ObjectInfo, BoxError> {
        if self.missing {
            return Err("missing".into());
        }
        Ok(self.info.clone())
    }

    async fn remove(&self, key: &str) -> Result<(), BoxError> {
        self.removed.lock().unwrap().push(key.to_owned());
        Ok(())
    }

    async fn copy(&self, from: &str, to: &str, _: i64) -> Result<(), BoxError> {
        self.copies
            .lock()
            .unwrap()
            .push((from.to_owned(), to.to_owned()));
        Ok(())
    }
}

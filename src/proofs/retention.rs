use std::sync::Arc;
use std::time::Duration;

use chrono::Utc;
use tokio::time::{MissedTickBehavior, interval};

use super::{Error, FileRemover, FileRetentionStore};

const RETENTION_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
const RETENTION_BATCH: i32 = 100;

pub struct FileRetentionService {
    store: Arc<dyn FileRetentionStore>,
    files: Option<Arc<dyn FileRemover>>,
}

impl FileRetentionService {
    pub fn new(store: Arc<dyn FileRetentionStore>, files: Option<Arc<dyn FileRemover>>) -> Self {
        Self { store, files }
    }

    pub async fn run_once(&self) -> Result<i32, Error> {
        let Some(files) = &self.files else {
            return Ok(0);
        };
        let due = self.store.files_due_for_deletion(RETENTION_BATCH).await?;
        let mut deleted = 0;
        for file in due {
            let proof_id = file.proof_id;
            if let Err(error) = files.remove(&file.object_key).await {
                tracing::error!(%proof_id, %error, "document deletion failed and will retry");
                continue;
            }
            if let Err(error) = self.store.mark_file_deleted(proof_id).await {
                tracing::error!(%proof_id, %error, "document deletion not recorded and will retry");
                continue;
            }
            deleted += 1;
        }
        Ok(deleted)
    }

    async fn end_expired_authority(&self) {
        match self.store.expire_authority(Utc::now()).await {
            Err(error) => {
                tracing::error!(%error, "expired listing permissions were not withdrawn");
            }
            Ok(withdrawn) if withdrawn > 0 => {
                tracing::info!(withdrawn, "expired listing permissions withdrawn");
            }
            Ok(_) => {}
        }
    }

    async fn run_cycle(&self) {
        self.end_expired_authority().await;
        if self.files.is_none() {
            return;
        }
        loop {
            let deleted = match self.run_once().await {
                Ok(deleted) => deleted,
                Err(error) => {
                    tracing::error!(%error, "document deletion cycle stopped");
                    return;
                }
            };
            if deleted > 0 {
                tracing::info!(deleted, "stored ownership documents deleted");
            }
            if deleted < RETENTION_BATCH {
                return;
            }
        }
    }

    pub async fn run(&self) {
        let mut ticker = interval(RETENTION_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            self.run_cycle().await;
        }
    }
}

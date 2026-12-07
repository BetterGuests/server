use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::Notify;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use uuid::Uuid;

use super::{DEFAULT_REVIEW_LIMIT, Error, Objects};

pub const DEFAULT_AUDIT_RETENTION: Duration = Duration::from_secs(365 * 24 * 60 * 60);
pub const WORKER_INTERVAL: Duration = Duration::from_secs(5 * 60);
const DELETION_BATCH: i32 = 100;
const MAX_BATCHES_PER_RUN: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletionCandidate {
    pub document_id: Uuid,
    pub session_id: Uuid,
    pub object_key: String,
}

#[async_trait]
pub trait DocumentMarker: Send + Sync {
    async fn mark_deleted(&self, document_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait AuditPurger: Send + Sync {
    async fn purge_audit(&self, keep: Duration) -> Result<i32, Error>;
}

#[async_trait]
pub trait NonceForgetter: Send + Sync {
    async fn forget_old_nonces(&self) -> Result<i32, Error>;
}

#[async_trait]
pub trait FaceScoreEraser: Send + Sync {
    async fn erase_face_scores(&self) -> Result<i32, Error>;
}

#[async_trait]
pub trait WorkerStore: DocumentMarker {
    async fn close_stale(&self, review_limit: Duration) -> Result<i32, Error>;
    async fn documents_to_delete(&self, batch: i32) -> Result<Vec<DeletionCandidate>, Error>;

    fn audit_purger(&self) -> Option<&dyn AuditPurger> {
        None
    }

    fn nonce_forgetter(&self) -> Option<&dyn NonceForgetter> {
        None
    }

    fn face_score_eraser(&self) -> Option<&dyn FaceScoreEraser> {
        None
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RunReport {
    pub closed: i32,
    pub deleted: usize,
    pub failed_deletes: usize,
}

pub struct Worker {
    store: Arc<dyn WorkerStore>,
    objects: Option<Arc<dyn Objects>>,
    review_limit: Duration,
    audit_keep: Duration,
    wake: Arc<Notify>,
}

impl Worker {
    pub fn new(
        store: Arc<dyn WorkerStore>,
        objects: Option<Arc<dyn Objects>>,
        review_limit: Duration,
    ) -> Self {
        let review_limit = if review_limit.is_zero() {
            DEFAULT_REVIEW_LIMIT
        } else {
            review_limit
        };
        Self {
            store,
            objects,
            review_limit,
            audit_keep: DEFAULT_AUDIT_RETENTION,
            wake: Arc::new(Notify::new()),
        }
    }

    pub fn with_audit_retention(mut self, keep: Duration) -> Self {
        self.audit_keep = keep;
        self
    }

    pub fn wake(&self) {
        self.wake.notify_one();
    }

    pub fn waker(&self) -> impl Fn() + Send + Sync + 'static {
        let wake = self.wake.clone();
        move || wake.notify_one()
    }

    pub async fn run_once(&self) -> Result<RunReport, Error> {
        let mut report = RunReport::default();
        self.clean(&mut report).await.map(|()| report)
    }

    async fn clean(&self, report: &mut RunReport) -> Result<(), Error> {
        report.closed = self.store.close_stale(self.review_limit).await?;
        if let Some(purger) = self.store.audit_purger() {
            purger.purge_audit(self.audit_keep).await?;
        }
        if let Some(forgetter) = self.store.nonce_forgetter() {
            forgetter.forget_old_nonces().await?;
        }
        let objects = self.objects.as_deref().ok_or(Error::StorageNotSetUp)?;
        for _ in 0..MAX_BATCHES_PER_RUN {
            let candidates = self.store.documents_to_delete(DELETION_BATCH).await?;
            let mut progress = 0;
            for candidate in &candidates {
                if objects.remove(&candidate.object_key).await.is_err()
                    || self
                        .store
                        .mark_deleted(candidate.document_id)
                        .await
                        .is_err()
                {
                    report.failed_deletes += 1;
                    continue;
                }
                report.deleted += 1;
                progress += 1;
            }
            if candidates.len() < DELETION_BATCH as usize || progress == 0 {
                break;
            }
        }
        if let Some(eraser) = self.store.face_score_eraser() {
            eraser.erase_face_scores().await?;
        }
        Ok(())
    }

    pub async fn run(&self) {
        let mut ticker = interval_at(Instant::now() + WORKER_INTERVAL, WORKER_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            match self.run_once().await {
                Err(error) => {
                    tracing::error!(error_kind = error.kind(), "ID document cleanup failed")
                }
                Ok(report) if report.failed_deletes > 0 => tracing::error!(
                    failed = report.failed_deletes,
                    deleted = report.deleted,
                    "ID documents could not be deleted"
                ),
                Ok(report) if report.closed > 0 || report.deleted > 0 => tracing::info!(
                    closed_sessions = report.closed,
                    deleted = report.deleted,
                    "ID document cleanup"
                ),
                Ok(_) => {}
            }
            tokio::select! {
                _ = ticker.tick() => {}
                () = self.wake.notified() => {}
            }
        }
    }
}

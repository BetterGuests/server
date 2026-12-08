use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::time::{MissedTickBehavior, interval};
use uuid::Uuid;

use super::*;

const SCAN_INTERVAL: Duration = Duration::from_secs(2 * 60);
const SCAN_BATCH: i32 = 10;
const MAX_DOCUMENT_SIZE: u64 = 15 << 20;
pub(super) const EXCERPT_CHARACTERS: usize = 500;
const ERROR_CHARACTERS: usize = 280;
const ENABLED_FLAG: &str = "PROOF_SCAN_ENABLED";
const AUTO_APPROVE_FLAG: &str = "PROOF_AUTO_APPROVE";

fn switched_on(lookup: impl Fn(&str) -> String, flag: &str) -> bool {
    lookup(flag).trim().eq_ignore_ascii_case("true")
}

pub fn enabled(lookup: impl Fn(&str) -> String) -> bool {
    switched_on(lookup, ENABLED_FLAG)
}

pub fn auto_approve_enabled(lookup: impl Fn(&str) -> String) -> bool {
    switched_on(lookup, AUTO_APPROVE_FLAG)
}

fn clip(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

pub(super) fn excerpt_of(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    clip(&words.join(" "), EXCERPT_CHARACTERS)
}

pub struct Service {
    store: Arc<dyn Store>,
    documents: Arc<dyn DocumentReader>,
    extractor: Arc<dyn TextExtractor>,
    now: fn() -> DateTime<Utc>,
}

impl Service {
    pub fn new(
        store: Arc<dyn Store>,
        documents: Arc<dyn DocumentReader>,
        extractor: Arc<dyn TextExtractor>,
    ) -> Self {
        Self {
            store,
            documents,
            extractor,
            now: Utc::now,
        }
    }

    pub fn with_clock(mut self, now: fn() -> DateTime<Utc>) -> Self {
        self.now = now;
        self
    }

    pub async fn scan(&self, due: &Due) -> Result<ScanResult, Error> {
        let data = self
            .documents
            .read(&due.object_key, MAX_DOCUMENT_SIZE)
            .await
            .map_err(|error| Error::Context("read document", error))?;
        let extracted = self.extractor.extract(&data, &due.content_type).await;
        let mut result = ScanResult {
            proof_id: due.proof_id,
            scanned_at: (self.now)(),
            ..ScanResult::default()
        };
        let text = match extracted {
            Ok(text) => text,
            Err(error) => {
                result.error = clip(&error.to_string(), ERROR_CHARACTERS);
                return Ok(result);
            }
        };
        (result.found_name, result.name_verdict) = find_name(&text, due.expected_name());
        result.address_matched = address_matches(&text, &due.address);
        result.document_date = latest_date(&text, result.scanned_at);
        result.excerpt = excerpt_of(&text);
        Ok(result)
    }

    pub async fn run_once(&self) -> Result<i32, Error> {
        let due = self.store.due_for_scan(SCAN_BATCH).await?;
        let mut scanned = 0;
        for proof in due {
            let proof_id = proof.proof_id;
            let result = match self.scan(&proof).await {
                Ok(result) => result,
                Err(error) => {
                    tracing::warn!(%proof_id, %error, "document scan will retry");
                    self.postpone(proof_id).await;
                    continue;
                }
            };
            match self.store.record(&result).await {
                Err(error) => {
                    tracing::error!(%proof_id, %error, "document scan not recorded and will retry");
                    self.postpone(proof_id).await;
                    continue;
                }
                Ok(true) => tracing::info!(%proof_id, "property proof approved automatically"),
                Ok(false) => {}
            }
            scanned += 1;
        }
        Ok(scanned)
    }

    async fn postpone(&self, proof_id: Uuid) {
        if let Err(error) = self.store.record_failure(proof_id).await {
            tracing::error!(%proof_id, %error, "failed document scan not postponed");
        }
    }

    async fn run_cycle(&self) {
        match self.store.forget_deleted_text().await {
            Err(error) => {
                tracing::error!(%error, "scan text for deleted documents was not cleared");
            }
            Ok(cleared) if cleared > 0 => {
                tracing::info!(cleared, "scan text cleared for deleted documents");
            }
            Ok(_) => {}
        }
        loop {
            let scanned = match self.run_once().await {
                Ok(scanned) => scanned,
                Err(error) => {
                    tracing::error!(%error, "document scan cycle stopped");
                    return;
                }
            };
            if scanned > 0 {
                tracing::info!(scanned, "ownership documents scanned");
            }
            if scanned < SCAN_BATCH {
                return;
            }
        }
    }

    pub async fn run(&self) {
        let mut ticker = interval(SCAN_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            self.run_cycle().await;
        }
    }
}

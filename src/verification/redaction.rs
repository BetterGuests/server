use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use uuid::Uuid;

use super::{Error, RedactionMarker};

pub const DEFAULT_RETENTION_DAYS: i32 = 30;
pub const DEFAULT_HOLD_CAP_DAYS: i32 = 1095;
pub const DEFAULT_PURGE_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);
pub const DEFAULT_PURGE_BATCH: i32 = 50;
const MAX_RETENTION_DAYS: i32 = 1095;
const MAX_PURGE_BATCH: i32 = 500;
const MIN_PURGE_INTERVAL: Duration = Duration::from_secs(60);
const MAX_DRAIN_PASSES_PER_CYCLE: usize = 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedactionConfig {
    pub enabled: bool,
    pub retention_days: i32,
    pub hold_cap_days: i32,
    pub interval: Duration,
    pub batch_size: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DueVerification {
    pub id: Uuid,
    pub account_id: Uuid,
}

#[async_trait]
pub trait RedactionStore: RedactionMarker {
    async fn list_due_for_redaction(
        &self,
        retention_days: i32,
        hold_cap_days: i32,
        batch_size: i32,
    ) -> Result<Vec<DueVerification>, Error>;
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RedactionReport {
    pub due: usize,
    pub redacted: usize,
    pub failed: usize,
}

impl RedactionConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        Self::from_lookup(|name| std::env::var(name).unwrap_or_default().trim().to_owned())
    }

    pub fn from_lookup(lookup: impl Fn(&str) -> String) -> anyhow::Result<Self> {
        let mut config = RedactionConfig {
            enabled: true,
            retention_days: DEFAULT_RETENTION_DAYS,
            hold_cap_days: DEFAULT_HOLD_CAP_DAYS,
            interval: DEFAULT_PURGE_INTERVAL,
            batch_size: DEFAULT_PURGE_BATCH,
        };
        let enabled = lookup("ID_PURGE_ENABLED");
        if !enabled.is_empty() {
            config.enabled = match enabled.as_str() {
                "1" | "t" | "T" | "true" | "TRUE" | "True" => true,
                "0" | "f" | "F" | "false" | "FALSE" | "False" => false,
                _ => anyhow::bail!("ID_PURGE_ENABLED must be true or false"),
            };
        }
        config.retention_days = int_setting(
            &lookup,
            "ID_RETENTION_DAYS",
            config.retention_days,
            MAX_RETENTION_DAYS,
        )?;
        config.hold_cap_days = int_setting(
            &lookup,
            "ID_HOLD_CAP_DAYS",
            config.hold_cap_days,
            MAX_RETENTION_DAYS,
        )?;
        config.batch_size = int_setting(
            &lookup,
            "ID_PURGE_BATCH",
            config.batch_size,
            MAX_PURGE_BATCH,
        )?;
        let interval = lookup("ID_PURGE_INTERVAL");
        if !interval.is_empty() {
            config.interval = parse_duration(&interval)
                .filter(|parsed| *parsed >= MIN_PURGE_INTERVAL)
                .ok_or_else(|| {
                    anyhow::anyhow!("ID_PURGE_INTERVAL must be a duration of at least 1m0s")
                })?;
        }
        anyhow::ensure!(
            config.hold_cap_days >= config.retention_days,
            "ID_HOLD_CAP_DAYS must be at least ID_RETENTION_DAYS"
        );
        Ok(config)
    }
}

fn int_setting(
    lookup: &impl Fn(&str) -> String,
    name: &str,
    fallback: i32,
    max: i32,
) -> anyhow::Result<i32> {
    let value = lookup(name);
    if value.is_empty() {
        return Ok(fallback);
    }
    match value.parse::<i32>() {
        Ok(parsed) if (1..=max).contains(&parsed) => Ok(parsed),
        _ => anyhow::bail!("{name} must be a whole number from 1 to {max}"),
    }
}

fn parse_duration(text: &str) -> Option<Duration> {
    let mut rest = text.strip_prefix('+').unwrap_or(text);
    if rest == "0" {
        return Some(Duration::ZERO);
    }
    if rest.is_empty() {
        return None;
    }
    let mut nanoseconds = 0f64;
    while !rest.is_empty() {
        let number_end = rest
            .find(|character: char| !character.is_ascii_digit() && character != '.')
            .unwrap_or(rest.len());
        let (number, after) = rest.split_at(number_end);
        let unit_end = after
            .find(|character: char| character.is_ascii_digit() || character == '.')
            .unwrap_or(after.len());
        let (unit, next) = after.split_at(unit_end);
        let scale = match unit {
            "ns" => 1.0,
            "us" | "µs" | "μs" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            _ => return None,
        };
        nanoseconds += number.parse::<f64>().ok()? * scale;
        rest = next;
    }
    (nanoseconds <= i64::MAX as f64).then(|| Duration::from_nanos(nanoseconds as u64))
}

pub struct RedactionService {
    store: Arc<dyn RedactionStore>,
    config: RedactionConfig,
}

impl RedactionService {
    pub fn new(store: Arc<dyn RedactionStore>, config: RedactionConfig) -> Self {
        Self { store, config }
    }

    pub fn enabled(&self) -> bool {
        self.config.enabled
    }

    pub async fn run_once(&self) -> Result<RedactionReport, Error> {
        let due = self
            .store
            .list_due_for_redaction(
                self.config.retention_days,
                self.config.hold_cap_days,
                self.config.batch_size,
            )
            .await?;
        let mut report = RedactionReport {
            due: due.len(),
            ..RedactionReport::default()
        };
        for item in due {
            if let Err(error) = self.store.mark_redacted(item.id).await {
                report.failed += 1;
                tracing::error!(verification_id = %item.id, %error, "ID redaction not recorded");
                continue;
            }
            report.redacted += 1;
        }
        Ok(report)
    }

    pub async fn run_cycle(&self) -> RedactionReport {
        let mut total = RedactionReport::default();
        for _ in 0..MAX_DRAIN_PASSES_PER_CYCLE {
            let report = match self.run_once().await {
                Ok(report) => report,
                Err(error) => {
                    tracing::error!(%error, "ID redaction cycle stopped");
                    break;
                }
            };
            total.due += report.due;
            total.redacted += report.redacted;
            total.failed += report.failed;
            if report.due < self.config.batch_size as usize || report.redacted == 0 {
                break;
            }
        }
        if total.due > 0 {
            tracing::info!(
                due = total.due,
                redacted = total.redacted,
                failed = total.failed,
                "ID redaction cycle finished"
            );
        }
        total
    }

    pub async fn run(&self) {
        if !self.config.enabled {
            tracing::warn!("ID redaction is disabled; stored IDs will not be deleted on schedule");
            return;
        }
        self.run_cycle().await;
        let mut ticker = interval_at(Instant::now() + self.config.interval, self.config.interval);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            ticker.tick().await;
            self.run_cycle().await;
        }
    }
}

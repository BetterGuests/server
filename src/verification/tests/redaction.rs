use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use uuid::Uuid;

use super::super::{
    DueVerification, Error, RedactionConfig, RedactionMarker, RedactionReport, RedactionService,
    RedactionStore,
};

#[derive(Default)]
struct State {
    queue: Vec<DueVerification>,
    marked: Vec<Uuid>,
    list_calls: usize,
    asked: (i32, i32, i32),
}

#[derive(Default)]
struct FakeStore {
    state: Mutex<State>,
    list_fails: bool,
    mark_fails: bool,
    mark_hangs: bool,
}

#[async_trait]
impl RedactionMarker for FakeStore {
    async fn mark_redacted(&self, id: Uuid) -> Result<(), Error> {
        if self.mark_hangs {
            std::future::pending::<()>().await;
        }
        if self.mark_fails {
            return Err(Error::Other("db down".to_owned()));
        }
        let mut state = self.state.lock().unwrap();
        state.marked.push(id);
        state.queue.retain(|item| item.id != id);
        Ok(())
    }
}

#[async_trait]
impl RedactionStore for FakeStore {
    async fn list_due_for_redaction(
        &self,
        retention_days: i32,
        hold_cap_days: i32,
        batch_size: i32,
    ) -> Result<Vec<DueVerification>, Error> {
        let mut state = self.state.lock().unwrap();
        state.list_calls += 1;
        state.asked = (retention_days, hold_cap_days, batch_size);
        if self.list_fails {
            return Err(Error::Other("db down".to_owned()));
        }
        Ok(state
            .queue
            .iter()
            .take(batch_size as usize)
            .copied()
            .collect())
    }
}

fn due(count: usize) -> Vec<DueVerification> {
    (0..count)
        .map(|_| DueVerification {
            id: Uuid::new_v4(),
            account_id: Uuid::new_v4(),
        })
        .collect()
}

fn store_with(count: usize) -> FakeStore {
    FakeStore {
        state: Mutex::new(State {
            queue: due(count),
            ..State::default()
        }),
        ..FakeStore::default()
    }
}

fn config(batch_size: i32) -> RedactionConfig {
    RedactionConfig {
        enabled: true,
        retention_days: 30,
        hold_cap_days: 1095,
        interval: Duration::from_secs(3600),
        batch_size,
    }
}

fn service(store: &Arc<FakeStore>, batch_size: i32) -> RedactionService {
    RedactionService::new(store.clone(), config(batch_size))
}

fn report(due: usize, redacted: usize, failed: usize) -> RedactionReport {
    RedactionReport {
        due,
        redacted,
        failed,
    }
}

#[tokio::test]
async fn run_once_records_each_due_check() {
    let store = Arc::new(store_with(3));
    assert_eq!(
        service(&store, 10).run_once().await.unwrap(),
        report(3, 3, 0)
    );
    let state = store.state.lock().unwrap();
    assert_eq!(state.marked.len(), 3);
    assert_eq!(state.asked, (30, 1095, 10));
}

#[tokio::test]
async fn a_record_failure_is_counted_and_stays_due() {
    let store = Arc::new(FakeStore {
        mark_fails: true,
        ..store_with(2)
    });
    assert_eq!(
        service(&store, 10).run_once().await.unwrap(),
        report(2, 0, 2)
    );
    assert_eq!(store.state.lock().unwrap().queue.len(), 2);
}

#[tokio::test]
async fn run_once_returns_list_errors() {
    let store = Arc::new(FakeStore {
        list_fails: true,
        ..FakeStore::default()
    });
    assert!(service(&store, 10).run_once().await.is_err());
}

#[tokio::test]
async fn dropping_run_once_stops_further_redactions() {
    let store = Arc::new(FakeStore {
        mark_hangs: true,
        ..store_with(5)
    });
    let service = service(&store, 10);
    let outcome = tokio::time::timeout(Duration::from_millis(20), service.run_once()).await;
    assert!(outcome.is_err());
    assert!(store.state.lock().unwrap().marked.is_empty());
}

#[tokio::test]
async fn a_cycle_drains_every_batch_of_a_large_backlog() {
    let store = Arc::new(store_with(25));
    let total = service(&store, 10).run_cycle().await;
    assert_eq!(total.redacted, 25);
    assert!(store.state.lock().unwrap().queue.is_empty());
}

#[tokio::test]
async fn a_cycle_stops_when_nothing_can_be_redacted() {
    let store = Arc::new(FakeStore {
        mark_fails: true,
        ..store_with(10)
    });
    let total = service(&store, 10).run_cycle().await;
    assert_eq!(total.failed, 10);
    assert_eq!(store.state.lock().unwrap().list_calls, 1);
}

#[tokio::test]
async fn run_does_nothing_when_disabled() {
    let store = Arc::new(store_with(2));
    let service = RedactionService::new(
        store.clone(),
        RedactionConfig {
            enabled: false,
            ..config(10)
        },
    );
    tokio::time::timeout(Duration::from_secs(1), service.run())
        .await
        .unwrap();
    assert_eq!(store.state.lock().unwrap().list_calls, 0);
}

#[tokio::test]
async fn run_checks_at_start_and_stops_when_dropped() {
    let store = Arc::new(FakeStore::default());
    let service = service(&store, 10);
    let running = tokio::time::timeout(Duration::from_millis(50), service.run()).await;
    assert!(running.is_err());
    assert!(store.state.lock().unwrap().list_calls >= 1);
}

fn from(values: &[(&str, &str)]) -> anyhow::Result<RedactionConfig> {
    let values: HashMap<&str, &str> = values.iter().copied().collect();
    RedactionConfig::from_lookup(|name| values.get(name).copied().unwrap_or_default().to_owned())
}

#[test]
fn config_defaults() {
    let want = RedactionConfig {
        interval: Duration::from_secs(6 * 3600),
        ..config(50)
    };
    assert_eq!(from(&[]).unwrap(), want);
}

#[test]
fn config_overrides_and_rejects_bad_values() {
    let good = from(&[
        ("ID_RETENTION_DAYS", "7"),
        ("ID_HOLD_CAP_DAYS", "365"),
        ("ID_PURGE_BATCH", "5"),
        ("ID_PURGE_INTERVAL", "90m"),
        ("ID_PURGE_ENABLED", "false"),
    ])
    .unwrap();
    assert_eq!(
        good,
        RedactionConfig {
            enabled: false,
            retention_days: 7,
            hold_cap_days: 365,
            interval: Duration::from_secs(90 * 60),
            batch_size: 5,
        }
    );
    let bad: [&[(&str, &str)]; 10] = [
        &[("ID_RETENTION_DAYS", "0")],
        &[("ID_RETENTION_DAYS", "-5")],
        &[("ID_RETENTION_DAYS", "1096")],
        &[("ID_RETENTION_DAYS", "thirty")],
        &[("ID_HOLD_CAP_DAYS", "10"), ("ID_RETENTION_DAYS", "30")],
        &[("ID_PURGE_BATCH", "0")],
        &[("ID_PURGE_BATCH", "501")],
        &[("ID_PURGE_INTERVAL", "5s")],
        &[("ID_PURGE_INTERVAL", "soon")],
        &[("ID_PURGE_ENABLED", "maybe")],
    ];
    for values in bad {
        assert!(from(values).is_err(), "{values:?}");
    }
}

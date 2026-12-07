use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::server::supervise::{JOB_RESTART_FIRST, supervise};

#[tokio::test]
async fn a_job_is_restarted_after_a_panic() {
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = runs.clone();
    let supervised = supervise("flaky", move || {
        let run = counted.fetch_add(1, Ordering::SeqCst);
        async move {
            assert!(run > 0, "first run fails");
        }
    });
    tokio::time::timeout(3 * JOB_RESTART_FIRST, supervised)
        .await
        .expect("the supervisor restarts the job after a panic");
    assert_eq!(runs.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn supervision_stops_when_shutting_down() {
    let supervised = tokio::spawn(supervise("always panics", || async { panic!("boom") }));
    tokio::time::sleep(Duration::from_millis(50)).await;
    supervised.abort();
    let stopped = tokio::time::timeout(Duration::from_secs(1), supervised)
        .await
        .expect("the supervisor stops");
    assert!(stopped.is_err_and(|error| error.is_cancelled()));
}

use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use super::super::{Error, PauseApplier, VerificationPauseService};

#[derive(Default)]
struct RecordedPauses {
    days: Mutex<Option<(i32, i32)>>,
    fail: bool,
}

#[async_trait]
impl PauseApplier for RecordedPauses {
    async fn apply_verification_pauses(
        &self,
        valid_days: i32,
        grace_days: i32,
    ) -> Result<(), Error> {
        *self.days.lock().unwrap() = Some((valid_days, grace_days));
        if self.fail {
            return Err(Error::Other("statement timeout".to_owned()));
        }
        Ok(())
    }
}

#[tokio::test]
async fn the_pause_job_uses_the_same_window_as_the_id_check() {
    let stub = Arc::new(RecordedPauses::default());
    VerificationPauseService::new(stub.clone())
        .run_once()
        .await
        .unwrap();
    assert_eq!(*stub.days.lock().unwrap(), Some((365, 30)));
}

#[tokio::test]
async fn the_pause_job_reports_a_failed_run() {
    let stub = Arc::new(RecordedPauses {
        fail: true,
        ..RecordedPauses::default()
    });
    let error = VerificationPauseService::new(stub)
        .run_once()
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "statement timeout");
}

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, TimeDelta, TimeZone, Utc};
use uuid::Uuid;

use super::super::current::summarize;
use super::super::{
    Attempt, CompletedReader, CompletedVerification, CurrentChecker, CurrentVerifier, Error,
    ReviewState, Status,
};

struct CompletedStub {
    completed: Option<CompletedVerification>,
    fail: bool,
}

#[async_trait]
impl CompletedReader for CompletedStub {
    async fn latest_completed(&self, _: Uuid) -> Result<Option<CompletedVerification>, Error> {
        if self.fail {
            return Err(Error::Other("boom".to_owned()));
        }
        Ok(self.completed)
    }
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 23, 0, 0, 0).unwrap()
}

#[tokio::test]
async fn current_verification_id() {
    let id = Uuid::new_v4();
    let year = TimeDelta::days(365);
    let hour = TimeDelta::hours(1);
    let at = |age: TimeDelta| {
        Some(CompletedVerification {
            id,
            completed_at: now() - age,
        })
    };
    let cases = [
        ("never verified", None, false),
        ("verified yesterday", at(TimeDelta::hours(24)), true),
        ("verified just inside the window", at(year - hour), true),
        ("verified just outside the window", at(year + hour), false),
    ];
    for (case, completed, current) in cases {
        let verifier = CurrentVerifier::with_clock(
            Arc::new(CompletedStub {
                completed,
                fail: false,
            }),
            now,
        );
        let got = verifier
            .current_verification_id(Uuid::new_v4())
            .await
            .unwrap();
        assert_eq!(got, current.then_some(id), "{case}");
    }
    let failing = CurrentVerifier::with_clock(
        Arc::new(CompletedStub {
            completed: None,
            fail: true,
        }),
        now,
    );
    assert!(failing.current_verification_id(id).await.is_err());
}

#[test]
fn summarize_shows_the_latest_attempt() {
    let now = Utc.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap();
    let attempt = |status, review, completed_at| Attempt {
        status,
        review,
        revoked: false,
        completed_at,
    };
    let passed = attempt(Status::Completed, None, now - TimeDelta::hours(24));
    let lapsed = attempt(
        Status::Completed,
        None,
        now - TimeDelta::days(365) - TimeDelta::hours(1),
    );
    let fresh = |status, review| attempt(status, review, now);
    let revoked = Attempt {
        revoked: true,
        ..fresh(Status::Completed, None)
    };
    let cases = [
        ("nothing yet", vec![], "none", false),
        (
            "expired user sees the new failure",
            vec![fresh(Status::Failed, None), lapsed],
            "failed",
            false,
        ),
        (
            "abandoned attempt leaves the account stale",
            vec![fresh(Status::Created, None), lapsed],
            "stale",
            false,
        ),
        (
            "held change keeps the old pass",
            vec![fresh(Status::Completed, Some(ReviewState::Pending)), passed],
            "needs_review",
            true,
        ),
        (
            "rejected review reads as declined",
            vec![fresh(Status::Completed, Some(ReviewState::Rejected))],
            "declined",
            false,
        ),
        (
            "revoked pass does not verify",
            vec![revoked],
            "declined",
            false,
        ),
    ];
    for (case, attempts, status, verified) in cases {
        let got = summarize(&attempts, now);
        assert_eq!(got.status, status, "{case}");
        assert_eq!(got.verified, verified, "{case}");
    }
}

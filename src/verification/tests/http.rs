use std::sync::Arc;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use chrono::Utc;
use serde_json::Value;
use uuid::Uuid;

use super::super::{Attempt, Error, Status, StatusReader, VerificationHttp, get_status};
use crate::web::MaybeUser;

#[derive(Clone, Copy)]
struct StubStatus {
    status: Option<Status>,
    fail: bool,
}

#[async_trait]
impl StatusReader for StubStatus {
    async fn attempts(&self, _: Uuid) -> Result<Vec<Attempt>, Error> {
        if self.fail {
            return Err(Error::Other("pq: secret detail".to_owned()));
        }
        Ok(self
            .status
            .map(|status| Attempt {
                status,
                review: None,
                revoked: false,
                completed_at: Utc::now(),
            })
            .into_iter()
            .collect())
    }
}

async fn ask(stub: StubStatus, account: Option<Uuid>) -> (StatusCode, Value) {
    let handler = Arc::new(VerificationHttp::new(Some(Arc::new(stub)), None));
    let response: Response = get_status(State(handler), MaybeUser(account)).await;
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, serde_json::from_slice(&body).unwrap())
}

#[tokio::test]
async fn the_status_endpoint_reports_every_state() {
    let cases = [
        (None, "none", false),
        (Some(Status::Pending), "pending", false),
        (Some(Status::NeedsReview), "needs_review", false),
        (Some(Status::Declined), "declined", false),
        (Some(Status::Failed), "failed", false),
        (Some(Status::Expired), "expired", false),
        (Some(Status::Completed), "completed", true),
    ];
    for (status, want, verified) in cases {
        let stub = StubStatus {
            status,
            fail: false,
        };
        let (code, body) = ask(stub, Some(Uuid::new_v4())).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            body,
            serde_json::json!({ "status": want, "verified": verified })
        );
    }
}

#[tokio::test]
async fn the_status_endpoint_requires_authentication_and_hides_errors() {
    let stub = StubStatus {
        status: None,
        fail: true,
    };
    assert_eq!(ask(stub, None).await.0, StatusCode::UNAUTHORIZED);
    let (code, body) = ask(stub, Some(Uuid::new_v4())).await;
    assert_eq!(code, StatusCode::INTERNAL_SERVER_ERROR);
    assert!(!body.to_string().contains("secret detail"));
}

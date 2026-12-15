use std::sync::Arc;

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use uuid::Uuid;

use super::PassRecorder;
use crate::auth::BoxError;
use crate::verification::TEST_PASS_PREFIX;
use crate::web::{self, CurrentUser};

pub struct IdSkipService {
    passes: Arc<dyn PassRecorder>,
}

impl IdSkipService {
    pub fn new(passes: Arc<dyn PassRecorder>) -> Self {
        Self { passes }
    }

    pub async fn skip(&self, account_id: Uuid) -> Result<(), BoxError> {
        let reference = format!("{TEST_PASS_PREFIX}{}", Uuid::new_v4().simple());
        self.passes
            .record_pass(account_id, &reference, Utc::now())
            .await
            .map_err(|error| format!("pass the test ID check: {error}"))?;
        tracing::warn!(
            account_id = %account_id,
            reference = %reference,
            "ID check skipped for testing"
        );
        Ok(())
    }
}

fn no_content() -> Response {
    (
        StatusCode::NO_CONTENT,
        [(header::CACHE_CONTROL, "no-store")],
    )
        .into_response()
}

pub async fn id_skip_available(_: CurrentUser) -> Response {
    no_content()
}

pub async fn skip_id_check(
    State(service): State<Arc<IdSkipService>>,
    CurrentUser(account_id): CurrentUser,
) -> Response {
    match service.skip(account_id).await {
        Ok(()) => no_content(),
        Err(error) => {
            tracing::error!(%error, "ID skip request");
            web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong")
        }
    }
}

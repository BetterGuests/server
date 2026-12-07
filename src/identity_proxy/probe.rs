use std::time::Duration;

use axum::body::Bytes;
use axum::http::{Method, StatusCode};
use uuid::Uuid;

use super::proxy::kind;
use super::{Client, Error};

const PROBE_DELAY: Duration = Duration::from_secs(10);
const PROBE_ATTEMPTS: u32 = 5;
const PROBE_SPACING: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

impl Client {
    pub async fn probe(&self) -> Result<(), Error> {
        let response = self
            .signed(
                Uuid::nil(),
                Method::GET,
                "/internal/v1/status",
                Bytes::new(),
            )?
            .timeout(PROBE_TIMEOUT)
            .send()
            .await
            .map_err(|error| Error::Unreachable(kind(&error)))?;
        if response.status() != StatusCode::OK {
            return Err(Error::Answered(response.status().as_u16()));
        }
        Ok(())
    }

    pub async fn log_reachability(&self) {
        let mut wait = PROBE_DELAY;
        let mut failure = String::new();
        for _ in 0..PROBE_ATTEMPTS {
            tokio::time::sleep(wait).await;
            match self.probe().await {
                Ok(()) => {
                    tracing::info!(url = self.base_url(), "Identity service reachable");
                    return;
                }
                Err(error) => failure = error.to_string(),
            }
            wait = PROBE_SPACING;
        }
        tracing::error!(
            url = self.base_url(),
            error = failure,
            "Identity service probe failed"
        );
    }
}

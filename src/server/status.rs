use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use sqlx::{Connection, PgPool};

use super::mux::plain_error;
use crate::auth::BoxError;
use crate::web;

const READINESS_TIMEOUT: Duration = Duration::from_secs(2);
const TEXT: [(header::HeaderName, &str); 1] = [(header::CONTENT_TYPE, "text/plain; charset=utf-8")];

#[async_trait]
pub trait Pinger: Send + Sync {
    async fn ping(&self) -> Result<(), BoxError>;
}

#[async_trait]
impl Pinger for PgPool {
    async fn ping(&self) -> Result<(), BoxError> {
        self.acquire().await?.ping().await?;
        Ok(())
    }
}

pub async fn health() -> Response {
    tracing::debug!("Server is healthy");
    (StatusCode::OK, TEXT, "OK").into_response()
}

pub async fn ready(State(database): State<Arc<dyn Pinger>>) -> Response {
    let answered = tokio::time::timeout(READINESS_TIMEOUT, database.ping())
        .await
        .unwrap_or_else(|elapsed| Err(elapsed.into()));
    if let Err(error) = answered {
        tracing::error!(%error, "Database readiness check failed");
        return plain_error(StatusCode::SERVICE_UNAVAILABLE, "NOT READY\n");
    }
    (StatusCode::OK, TEXT, "READY").into_response()
}

#[derive(Serialize)]
struct Features {
    smart_search: bool,
}

pub async fn features(State(smart_search): State<bool>) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(&Features { smart_search }),
    )
        .into_response()
}

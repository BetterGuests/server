use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;

use super::{Error, Reader};
use crate::web::{self, CurrentUser};

pub async fn summary(
    State(reader): State<Arc<dyn Reader>>,
    CurrentUser(admin_id): CurrentUser,
) -> Response {
    match reader.summary(admin_id).await {
        Ok(summary) => web::json(StatusCode::OK, &summary),
        Err(Error::NotAdmin) => web::error(StatusCode::NOT_FOUND, "not found"),
        Err(error) => {
            tracing::error!(%error, "read user map");
            web::error(StatusCode::BAD_GATEWAY, "could not read members right now")
        }
    }
}

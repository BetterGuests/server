use std::sync::Arc;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;

use super::PostgresStore;
use crate::web::{self, CurrentUser};

pub async fn overview(
    State(store): State<Arc<PostgresStore>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    match store.overview(host_id).await {
        Ok(overview) => web::json(StatusCode::OK, &overview),
        Err(error) => {
            tracing::error!(%error, "List site bookings");
            web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong")
        }
    }
}

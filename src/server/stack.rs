use std::panic::AssertUnwindSafe;

use axum::Router;
use axum::extract::Request;
use axum::http::{StatusCode, header};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use futures_util::FutureExt;

use super::cors::{Cors, cors};
use super::panics;
use crate::middleware::{
    Budget, RateLimiter, by_client_ip, compress, limit, loggable_path, require_https,
    security_headers,
};

async fn recover(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let path = loggable_path(request.uri().path());
    match AssertUnwindSafe(next.run(request)).catch_unwind().await {
        Ok(response) => response,
        Err(panic) => {
            tracing::error!(
                error = panics::reason(panic.as_ref()),
                stack = panics::last_stack(),
                method = %method,
                path,
                "Panic recovered"
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                [(header::CONTENT_TYPE, "application/json")],
                r#"{"error":"internal server error"}"#,
            )
                .into_response()
        }
    }
}

pub fn with_middleware(inner: Router, origins: &[String]) -> Router {
    inner
        .layer(from_fn(recover))
        .layer(from_fn_with_state(
            RateLimiter::new(Budget::DEFAULT_PER_CLIENT, by_client_ip),
            limit,
        ))
        .layer(from_fn_with_state(Cors::new(origins), cors))
        .layer(from_fn(compress))
        .layer(from_fn(require_https))
        .layer(from_fn(security_headers))
        .layer(from_fn(recover))
}

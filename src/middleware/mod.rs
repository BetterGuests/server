mod compress;
mod rate_limit;

use std::any::Any;

use axum::extract::Request;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::server::mux::unescape;

pub use compress::compress;
pub use rate_limit::{Budget, Key, RateLimiter, by_client_ip, client_ip, everyone, limit};

pub fn loggable_path(path: &str) -> String {
    let mut shown = String::new();
    for segment in path.split('/').filter(|segment| !segment.is_empty()) {
        shown.push('/');
        shown.push_str(segment);
        let decoded = unescape(segment);
        if decoded.is_some_and(|name| name.eq_ignore_ascii_case(b"calendars")) {
            shown.push_str("/[hidden]");
            return shown;
        }
    }
    path.to_owned()
}

pub fn panic_response(panic: Box<dyn Any + Send + 'static>) -> Response {
    let reason = panic
        .downcast_ref::<String>()
        .map(String::as_str)
        .or_else(|| panic.downcast_ref::<&str>().copied())
        .unwrap_or("unknown panic");
    tracing::error!(error = reason, "Panic recovered");
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        [(header::CONTENT_TYPE, "application/json")],
        r#"{"error":"internal server error"}"#,
    )
        .into_response()
}

pub async fn require_https(request: Request, next: Next) -> Response {
    let plain = request
        .headers()
        .get("x-forwarded-proto")
        .is_some_and(|proto| !proto.is_empty() && proto != "https");
    if plain {
        return (
            StatusCode::BAD_REQUEST,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            "HTTPS required\n",
        )
            .into_response();
    }
    next.run(request).await
}

pub async fn security_headers(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    for (name, value) in [
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("strict-transport-security", "max-age=31536000"),
    ] {
        headers
            .entry(HeaderName::from_static(name))
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::routing::get;
    use tower::ServiceExt;
    use tower_http::catch_panic::CatchPanicLayer;

    async fn answer(app: Router, proto: Option<&str>) -> Response {
        let mut request = Request::builder().uri("/");
        if let Some(proto) = proto {
            request = request.header("x-forwarded-proto", proto);
        }
        app.oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn plain_http_is_refused_and_everything_else_passes() {
        let app = Router::new()
            .route("/", get(|| async { "ok" }))
            .layer(axum::middleware::from_fn(require_https));
        assert_eq!(answer(app.clone(), Some("http")).await.status(), 400);
        assert_eq!(answer(app.clone(), Some("https")).await.status(), 200);
        assert_eq!(answer(app, None).await.status(), 200);
    }

    #[tokio::test]
    async fn a_panic_becomes_a_500_with_the_baseline_headers() {
        async fn boom() -> &'static str {
            panic!("boom")
        }
        let app = Router::new()
            .route("/", get(boom))
            .layer(CatchPanicLayer::custom(panic_response))
            .layer(axum::middleware::from_fn(security_headers));
        let response = answer(app, None).await;
        assert_eq!(response.status(), 500);
        for (name, value) in [
            ("content-type", "application/json"),
            ("x-content-type-options", "nosniff"),
            ("x-frame-options", "DENY"),
            ("referrer-policy", "no-referrer"),
            ("strict-transport-security", "max-age=31536000"),
        ] {
            assert_eq!(response.headers()[name], value, "{name}");
        }
    }

    #[tokio::test]
    async fn a_handler_that_does_not_panic_keeps_its_own_status() {
        let app = Router::new()
            .route("/", get(|| async { StatusCode::IM_A_TEAPOT }))
            .layer(CatchPanicLayer::custom(panic_response));
        assert_eq!(answer(app, None).await.status(), 418);
    }
}

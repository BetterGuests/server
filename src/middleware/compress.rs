use std::io::Write;

use axum::body::Body;
use axum::extract::Request;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use flate2::Compression;
use flate2::write::GzEncoder;

const MIN_COMPRESSED_BYTES: usize = 1024;
const COMPRESSION_LEVEL: u32 = 5;

pub async fn compress(request: Request, next: Next) -> Response {
    if request.headers().contains_key(header::UPGRADE) {
        return next.run(request).await;
    }
    let wanted = request.method() != Method::HEAD
        && request
            .headers()
            .get(header::ACCEPT_ENCODING)
            .and_then(|value| value.to_str().ok())
            .is_some_and(accepts_gzip);
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .append(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if !wanted || !compressible(&response) {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let Ok(plain) = axum::body::to_bytes(body, usize::MAX).await else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    if plain.len() < MIN_COMPRESSED_BYTES {
        return Response::from_parts(parts, Body::from(plain));
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(COMPRESSION_LEVEL));
    let Ok(packed) = encoder.write_all(&plain).and_then(|()| encoder.finish()) else {
        return Response::from_parts(parts, Body::from(plain));
    };
    parts
        .headers
        .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(packed))
}

fn compressible(response: &Response) -> bool {
    let json = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"));
    json && !response.headers().contains_key(header::CONTENT_ENCODING)
}

fn accepts_gzip(header: &str) -> bool {
    for offer in header.split(',') {
        let offer = offer.trim();
        let (name, parameters) = offer.split_once(';').unwrap_or((offer, ""));
        if !name.trim().eq_ignore_ascii_case("gzip") {
            continue;
        }
        return match parameters.trim().strip_prefix("q=") {
            None => true,
            Some(weight) => weight.parse::<f64>().is_ok_and(|quality| quality > 0.0),
        };
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::routing::get;
    use std::io::Read;
    use tower::ServiceExt;
    use tower_http::catch_panic::CatchPanicLayer;

    fn gunzip(body: &[u8]) -> String {
        let mut text = String::new();
        flate2::read::GzDecoder::new(body)
            .read_to_string(&mut text)
            .unwrap();
        text
    }

    async fn send(app: Router, extra: &[(&str, &str)]) -> (Response, Vec<u8>) {
        let mut request = Request::builder()
            .uri("/")
            .header(header::ACCEPT_ENCODING, "gzip");
        for (name, value) in extra {
            request = request.header(*name, *value);
        }
        let response = app
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX)
            .await
            .unwrap()
            .to_vec();
        (Response::from_parts(parts, Body::empty()), bytes)
    }

    fn large_json() -> Response {
        (
            [(header::CONTENT_TYPE, "application/json")],
            "a".repeat(4096),
        )
            .into_response()
    }

    fn compressed(app: Router) -> Router {
        app.layer(axum::middleware::from_fn(compress))
    }

    async fn fetch(content_type: &'static str, size: usize, encoding: &str) -> (Response, Vec<u8>) {
        let app = Router::new()
            .route(
                "/",
                get(move || async move {
                    (
                        StatusCode::CREATED,
                        [(header::CONTENT_TYPE, content_type)],
                        "a".repeat(size),
                    )
                }),
            )
            .layer(axum::middleware::from_fn(compress));
        let request = Request::builder()
            .uri("/")
            .header(header::ACCEPT_ENCODING, encoding)
            .body(Body::empty())
            .unwrap();
        let (parts, body) = app.oneshot(request).await.unwrap().into_parts();
        let bytes = axum::body::to_bytes(body, usize::MAX)
            .await
            .unwrap()
            .to_vec();
        (Response::from_parts(parts, Body::empty()), bytes)
    }

    #[tokio::test]
    async fn large_json_is_gzipped_and_keeps_its_status() {
        let (response, body) = fetch("application/json", 4096, "br, gzip").await;
        assert_eq!(response.status(), 201);
        assert_eq!(response.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(response.headers()[header::VARY], "Accept-Encoding");
        assert!(body.len() < 4096);
        assert_eq!(gunzip(&body), "a".repeat(4096));
    }

    #[tokio::test]
    async fn small_other_or_refused_responses_are_untouched() {
        for (content_type, size, encoding) in [
            ("application/json", 10, "gzip"),
            ("text/plain", 4096, "gzip"),
            ("application/json", 4096, "gzip;q=0, br"),
            ("application/json", 4096, "br"),
        ] {
            let (response, body) = fetch(content_type, size, encoding).await;
            assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
            assert_eq!(body.len(), size);
        }
    }

    #[tokio::test]
    async fn json_written_in_several_pieces_arrives_whole() {
        let app = compressed(Router::new().route(
            "/",
            get(|| async {
                let pieces = ["a".repeat(4096), "\n".to_owned()];
                (
                    [(header::CONTENT_TYPE, "application/json; charset=utf-8")],
                    Body::from_stream(futures_util::stream::iter(
                        pieces.map(Ok::<_, std::io::Error>),
                    )),
                )
            }),
        ));
        let (_, body) = send(app, &[]).await;
        assert_eq!(gunzip(&body), "a".repeat(4096) + "\n");
    }

    #[tokio::test]
    async fn upgrades_and_empty_responses_are_left_alone() {
        let upgrade = compressed(Router::new().route("/", get(|| async { large_json() })));
        let (response, body) = send(upgrade, &[("upgrade", "websocket")]).await;
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        assert!(!response.headers().contains_key(header::VARY));
        assert_eq!(body.len(), 4096);

        let empty = compressed(Router::new().route("/", get(|| async { StatusCode::NO_CONTENT })));
        let (response, body) = send(empty, &[]).await;
        assert_eq!(response.status(), 204);
        assert!(!response.headers().contains_key(header::CONTENT_ENCODING));
        assert!(body.is_empty());
    }

    #[tokio::test]
    async fn a_panic_under_compression_is_still_answered_with_a_500() {
        async fn boom() -> Response {
            panic!("boom")
        }
        let app = compressed(Router::new().route("/", get(boom)))
            .layer(CatchPanicLayer::custom(crate::middleware::panic_response));
        let (response, _) = send(app, &[]).await;
        assert_eq!(response.status(), 500);
    }
}

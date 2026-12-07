use axum::routing::any;

use super::*;

fn mux() -> Mux {
    let mut mux = Mux::new();
    for pattern in [
        "GET /health",
        "GET /api/v1/listings",
        "GET /api/v1/listings/featured",
        "GET /api/v1/listings/{listing_id}",
        "DELETE /api/v1/listings/{listing_id}",
        "/api/v1/",
        "/mcp",
    ] {
        mux.handle(pattern, any(move || async move { pattern }));
    }
    mux
}

async fn answer(mux: &Mux, method: &str, target: &str) -> (u16, String, String) {
    let request = Request::builder()
        .method(method)
        .uri(target)
        .body(Body::empty())
        .unwrap();
    let response = mux.serve(request).await;
    let status = response.status().as_u16();
    let extra = [header::ALLOW, header::LOCATION]
        .iter()
        .filter_map(|name| response.headers().get(name))
        .filter_map(|value| value.to_str().ok())
        .collect::<String>();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, extra, String::from_utf8_lossy(&body).into_owned())
}

#[tokio::test]
async fn the_most_specific_pattern_wins_and_get_also_answers_head() {
    let mux = mux();
    for (method, path, pattern) in [
        (
            "GET",
            "/api/v1/listings/featured",
            "GET /api/v1/listings/featured",
        ),
        ("HEAD", "/api/v1/listings/featured", ""),
        (
            "GET",
            "/api/v1/listings/abc",
            "GET /api/v1/listings/{listing_id}",
        ),
        ("GET", "/api/v1/li%73tings", "GET /api/v1/listings"),
        (
            "DELETE",
            "/api/v1/listings/featured",
            "DELETE /api/v1/listings/{listing_id}",
        ),
        ("PUT", "/api/v1/listings", "/api/v1/"),
        ("GET", "/api/v1/listings/", "/api/v1/"),
        ("GET", "/api/v1/", "/api/v1/"),
        ("PATCH", "/mcp", "/mcp"),
    ] {
        assert_eq!(
            answer(&mux, method, path).await.2,
            pattern,
            "{method} {path}"
        );
    }
}

#[tokio::test]
async fn wrong_methods_slashes_and_unclean_paths_answer_like_the_previous_server() {
    let mux = mux();
    assert_eq!(
        answer(&mux, "POST", "/health").await,
        (405, "GET, HEAD".into(), "Method Not Allowed\n".into())
    );
    assert_eq!(
        answer(&mux, "GET", "/health/").await,
        (404, String::new(), "404 page not found\n".into())
    );
    assert_eq!(
        answer(&mux, "GET", "/api/v1?a=1").await,
        (
            307,
            "/api/v1/?a=1".into(),
            "<a href=\"/api/v1/?a=1\">Temporary Redirect</a>.\n\n".into()
        )
    );
    assert_eq!(
        answer(&mux, "POST", "//health").await,
        (307, "/health".into(), String::new())
    );
    assert_eq!(answer(&mux, "GET", "/a/../health").await.1, "/health");
    assert_eq!(answer(&mux, "GET", "/mcp/").await.0, 404);
}

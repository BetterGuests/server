use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode, header};
use axum::routing::{get, post};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::*;
use super::service::StoreStub;
use crate::web::CurrentUser;

struct CreatorStub {
    already_reviewed: bool,
}

#[async_trait]
impl Creator for CreatorStub {
    async fn create_review(&self, _: Uuid, input: CreateReviewInput) -> Result<Review, Error> {
        if self.already_reviewed {
            return Err(Error::ReviewAlreadyExists);
        }
        Ok(Review {
            id: Uuid::new_v4(),
            booking_id: input.booking_id,
            ..Review::default()
        })
    }
}

fn app(already_reviewed: bool) -> Router {
    let reader = Arc::new(ReviewService::new(Arc::new(StoreStub::default())));
    let api = ReviewApi::new(Arc::new(CreatorStub { already_reviewed }), reader);
    Router::new()
        .route("/reviews", post(create_review).get(reviews_for_listings))
        .route("/listings/{listing_id}/reviews", get(listing_reviews))
        .route(
            "/listings/{listing_id}/reviews/summary",
            get(listing_review_summary),
        )
        .with_state(Arc::new(api))
}

async fn send(
    app: Router,
    signed_in: bool,
    method: Method,
    path: &str,
    body: String,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body))
        .unwrap();
    if signed_in {
        request.extensions_mut().insert(CurrentUser(Uuid::new_v4()));
    }
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    assert!(response.headers().get(header::CACHE_CONTROL).is_none() || !signed_in);
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn create(already_reviewed: bool, body: String) -> StatusCode {
    send(app(already_reviewed), true, Method::POST, "/reviews", body)
        .await
        .0
}

#[tokio::test]
async fn create_review_maps_conflict() {
    let body =
        r#"{"booking_id":"11111111-1111-4111-8111-111111111111","rating":5,"comment":"Great"}"#;
    assert_eq!(create(true, body.to_owned()).await, StatusCode::CONFLICT);
    assert_eq!(create(false, body.to_owned()).await, StatusCode::CREATED);
}

#[tokio::test]
async fn create_review_requires_authentication() {
    let (status, _) = send(app(false), false, Method::POST, "/reviews", "{}".to_owned()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn create_review_rejects_bad_bodies() {
    let oversized = format!(r#"{{"comment":"{}"}}"#, "a".repeat(2 << 20));
    for body in [
        oversized.as_str(),
        r#"{"rating":5,"comment":"ok","unexpected":"field"}"#,
        r#"{"rating":5,"categories":{"unexpected":1}}"#,
        r#"{"rating":5,"categories":[1,2,3,4,5,5]}"#,
        r#"{"rating":"#,
    ] {
        assert_eq!(
            create(false, body.to_owned()).await,
            StatusCode::BAD_REQUEST
        );
    }
}

#[tokio::test]
async fn reviews_for_listings_checks_the_batch() {
    let batch = |count: usize| {
        (0..count)
            .map(|_| format!("listing_id={}", Uuid::new_v4()))
            .collect::<Vec<_>>()
            .join("&")
    };
    for (query, wanted) in [
        (batch(2), StatusCode::OK),
        (String::new(), StatusCode::OK),
        ("listing_id=1+OR+1%3D1".to_owned(), StatusCode::BAD_REQUEST),
        (batch(25), StatusCode::BAD_REQUEST),
    ] {
        let path = format!("/reviews?{query}");
        let (status, body) = send(app(false), false, Method::GET, &path, String::new()).await;
        assert_eq!(status, wanted, "{query}");
        if wanted == StatusCode::OK {
            assert_eq!(body, "{\"reviews\":[]}\n");
        }
    }
}

#[tokio::test]
async fn public_listing_reads_answer_like_the_previous_server() {
    let listing_id = Uuid::new_v4();
    let path = format!("/listings/{listing_id}/reviews/summary");
    let (status, body) = send(app(false), false, Method::GET, &path, String::new()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, "{\"review_count\":0}\n");

    let (status, body) = send(
        app(false),
        false,
        Method::GET,
        "/listings/nope/reviews",
        String::new(),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, "{\"error\":\"listing not found\"}\n");

    let path = format!("/listings/{listing_id}/reviews");
    let (_, body) = send(app(false), false, Method::GET, &path, String::new()).await;
    assert!(
        body.starts_with(r#"{"count":0,"average":0,"categories":{},"reviews":["#),
        "{body}"
    );
}

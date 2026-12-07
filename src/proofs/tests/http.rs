use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Method, Request, StatusCode};
use axum::routing::{get, post};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::*;
use super::stubs::StoreStub;
use crate::web::CurrentUser;

type Failure = fn() -> Option<Error>;

struct FailingQueue(Failure);

impl FailingQueue {
    fn outcome(&self) -> Result<(), Error> {
        (self.0)().map_or(Ok(()), Err)
    }

    fn items(&self) -> Result<Vec<ReviewItem>, Error> {
        self.outcome().map(|()| Vec::new())
    }
}

#[async_trait]
impl ReviewQueue for FailingQueue {
    async fn list_submitted(&self, _: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.items()
    }

    async fn list_approved(&self, _: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.items()
    }

    async fn list_rejected(&self, _: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.items()
    }

    async fn decide(&self, _: Uuid, _: Uuid, _: &str, _: &str) -> Result<(), Error> {
        self.outcome()
    }

    async fn revoke(&self, _: Uuid, _: Uuid, _: &str) -> Result<(), Error> {
        self.outcome()
    }

    async fn overturn(&self, _: Uuid, _: Uuid, _: &str) -> Result<(), Error> {
        self.outcome()
    }

    async fn erase(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        self.outcome()
    }
}

fn router(failure: Failure) -> Router {
    let service = Arc::new(ProofService::new(Arc::new(StoreStub::default()), None));
    let api = ProofApi::new(service.clone(), service, Arc::new(FailingQueue(failure)));
    Router::new()
        .route("/me", get(me))
        .route("/proofs", get(list_for_review))
        .route("/proofs/{proof_id}/revoke", post(revoke))
        .route("/proofs/{proof_id}/decision", post(decide))
        .with_state(Arc::new(api))
}

async fn call(
    failure: Failure,
    method: Method,
    path: &str,
    signed_in: bool,
    body: &str,
) -> (StatusCode, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if signed_in {
        request.extensions_mut().insert(CurrentUser(Uuid::new_v4()));
    }
    let response = router(failure).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 16)
        .await
        .unwrap();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn decision(failure: Failure, body: &str) -> (StatusCode, String) {
    let path = format!("/proofs/{}/decision", Uuid::new_v4());
    call(failure, Method::POST, &path, true, body).await
}

#[tokio::test]
async fn admin_endpoints_map_errors_to_status_codes() {
    let cases: [(&str, Failure, StatusCode); 6] = [
        ("allowed", || None, StatusCode::OK),
        (
            "not an admin",
            || Some(Error::NotAdmin),
            StatusCode::FORBIDDEN,
        ),
        (
            "already decided",
            || Some(Error::NotAwaitingReview),
            StatusCode::CONFLICT,
        ),
        (
            "missing proof",
            || Some(Error::ProofNotFound),
            StatusCode::NOT_FOUND,
        ),
        (
            "missing reason",
            || Some(Error::ReasonRequired),
            StatusCode::BAD_REQUEST,
        ),
        (
            "unexpected failure",
            || {
                Some(Error::Context(
                    "database password is hunter2",
                    "hunter2".into(),
                ))
            },
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ];
    for (name, failure, want) in cases {
        let (status, body) = decision(failure, r#"{"decision":"approve"}"#).await;
        assert_eq!(status, want, "{name}");
        assert!(!body.contains("hunter2"), "{name}");
    }
}

#[tokio::test]
async fn admin_endpoints_require_authentication() {
    let proof = Uuid::new_v4();
    for (method, path) in [
        (Method::GET, "/proofs".to_owned()),
        (Method::POST, format!("/proofs/{proof}/revoke")),
        (Method::POST, format!("/proofs/{proof}/decision")),
        (Method::GET, "/me".to_owned()),
    ] {
        let (status, _) = call(|| None, method, &path, false, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn decide_rejects_bad_bodies() {
    let unknown = decision(|| None, r#"{"decision":"approve","reviewed_by":"x"}"#).await;
    let twice = decision(|| None, r#"{"decision":"approve"} {}"#).await;

    assert_eq!(unknown.0, StatusCode::BAD_REQUEST);
    assert_eq!(unknown.1, "{\"error\":\"invalid JSON request\"}\n");
    assert_eq!(
        twice.1,
        "{\"error\":\"request body must contain one JSON object\"}\n"
    );
}

#[tokio::test]
async fn responses_keep_their_shape() {
    let listed = call(|| None, Method::GET, "/proofs?status=approved", true, "").await;
    let decided = call(
        || None,
        Method::POST,
        "/proofs/00000000-0000-0000-0000-000000000001/decision",
        true,
        r#"{"decision":"approve"}"#,
    )
    .await;
    let missing = call(|| None, Method::POST, "/proofs/nope/revoke", true, "{}").await;

    assert_eq!(listed.1, "{\"proofs\":[]}\n");
    assert_eq!(
        decided.1,
        "{\"decision\":\"approve\",\"id\":\"00000000-0000-0000-0000-000000000001\"}\n"
    );
    assert_eq!(missing.0, StatusCode::NOT_FOUND);
    assert_eq!(missing.1, "{\"error\":\"proof not found\"}\n");
}

#[test]
fn submissions_decode_like_the_previous_server() {
    let decoded: Submission = crate::web::decode(
        br#"{"relationship":null,"attachments":[null,{"kind":"a","object_key":null}]}"#,
    )
    .unwrap();

    assert_eq!(decoded.attachments.len(), 2);
    assert_eq!(decoded.attachments[1].kind, "a");
    assert!(crate::web::decode::<Submission>(br#"{"attachments":[["a","b"]]}"#).is_none());
    assert!(crate::web::decode::<Submission>(br#"{"attachments":[{"extra":1}]}"#).is_none());
}

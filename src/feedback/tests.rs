use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use tower::ServiceExt;

use super::*;
use crate::testing;
use crate::web::CurrentUser;

const PNG_HEADER: &[u8] = b"\x89PNG\r\n\x1a\n";

#[derive(Default)]
struct StoreStub {
    created: Mutex<Vec<Entry>>,
}

#[async_trait]
impl Store for StoreStub {
    async fn create(&self, entry: &Entry) -> Result<(), Error> {
        self.created.lock().unwrap().push(entry.clone());
        Ok(())
    }

    async fn list(&self, _: Uuid, _: bool, _: i64) -> Result<Vec<Item>, Error> {
        Ok(Vec::new())
    }

    async fn screenshot(&self, _: Uuid, _: Uuid) -> Result<Screenshot, Error> {
        Ok(Screenshot {
            content_type: "image/png".to_owned(),
            data: PNG_HEADER.to_vec(),
        })
    }

    async fn resolve(&self, _: Uuid, _: Uuid, _: DateTime<Utc>) -> Result<(), Error> {
        Ok(())
    }
}

struct Admins(bool);

#[async_trait]
impl AdminChecker for Admins {
    async fn is_admin(&self, _: Uuid) -> Result<bool, BoxError> {
        Ok(self.0)
    }
}

fn service(admin: bool) -> (Arc<FeedbackService>, Arc<StoreStub>) {
    let store = Arc::new(StoreStub::default());
    (
        Arc::new(FeedbackService::new(store.clone(), Arc::new(Admins(admin)))),
        store,
    )
}

fn valid() -> Submission {
    Submission {
        kind: KIND_BUG.to_owned(),
        step: STEP_ARRIVAL.to_owned(),
        message: "The code did not show.".to_owned(),
        platform: PLATFORM_WEB.to_owned(),
        page: "/trips".to_owned(),
        screenshot: Vec::new(),
    }
}

#[tokio::test]
async fn send_rejects_what_it_cannot_store() {
    type Change = fn(&mut Submission);
    let cases: [(&str, Change, &str); 8] = [
        (
            "unknown step",
            |s| s.step = "lunch".into(),
            "that feedback is not valid",
        ),
        (
            "unknown kind",
            |s| s.kind = "rant".into(),
            "that feedback is not valid",
        ),
        (
            "unknown platform",
            |s| s.platform = "fax".into(),
            "that feedback is not valid",
        ),
        (
            "blank message",
            |s| s.message = "  ".into(),
            "tell us what happened in 4000 characters or fewer",
        ),
        (
            "long message",
            |s| s.message = "a".repeat(MAX_MESSAGE_RUNES + 1),
            "tell us what happened in 4000 characters or fewer",
        ),
        (
            "not an image",
            |s| s.screenshot = b"<svg onload=alert(1)>".to_vec(),
            "attach a PNG or JPEG screenshot of 2 MB or less",
        ),
        (
            "oversize image",
            |s| {
                s.screenshot = PNG_HEADER.to_vec();
                s.screenshot.resize(MAX_SCREENSHOT_BYTES + 8, 0);
            },
            "attach a PNG or JPEG screenshot of 2 MB or less",
        ),
        (
            "very long address",
            |s| s.page = format!("/{}", "a".repeat(MAX_PAGE_RUNES)),
            "that feedback is not valid",
        ),
    ];
    for (name, change, want) in cases {
        let (service, store) = service(false);
        let mut submission = valid();
        change(&mut submission);
        let error = service.send(Uuid::new_v4(), submission).await.unwrap_err();
        assert_eq!(error.to_string(), want, "{name}");
        assert!(store.created.lock().unwrap().is_empty(), "{name}");
    }
}

#[tokio::test]
async fn send_never_keeps_the_query_string_which_can_hold_private_tokens() {
    let (service, store) = service(false);
    let mut submission = valid();
    submission.page = "/unsubscribe?token=secret#part".to_owned();
    submission.screenshot = PNG_HEADER.to_vec();
    service.send(Uuid::new_v4(), submission).await.unwrap();
    let created = store.created.lock().unwrap();
    assert_eq!(created[0].submission.page, "/unsubscribe");
    assert_eq!(created[0].screenshot_type, "image/png");
}

#[tokio::test]
async fn only_admins_read_or_close_feedback() {
    let (service, _) = service(false);
    let (admin, id) = (Uuid::new_v4(), Uuid::new_v4());
    assert!(matches!(
        service.list(admin, true).await,
        Err(Error::NotAdmin)
    ));
    assert!(matches!(
        service.screenshot(admin, id).await,
        Err(Error::NotAdmin)
    ));
    assert!(matches!(
        service.resolve(admin, id).await,
        Err(Error::NotAdmin)
    ));
}

fn router(service: Arc<FeedbackService>) -> Router {
    Router::new()
        .route("/feedback", post(send_feedback).get(list_feedback))
        .route(
            "/feedback/{feedback_id}/screenshot",
            get(feedback_screenshot),
        )
        .route("/feedback/{feedback_id}/resolve", post(resolve_feedback))
        .with_state(service)
}

async fn call(admin: bool, method: &str, uri: &str, body: impl Into<Body>) -> Response {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .body(body.into())
        .unwrap();
    request.extensions_mut().insert(CurrentUser(Uuid::new_v4()));
    router(service(admin).0).oneshot(request).await.unwrap()
}

async fn answer(response: Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

#[tokio::test]
async fn the_request_body_is_decoded_as_before() {
    let good = r#"{"kind":"bug","step":"arrival","message":"x","platform":"web","page":null,"screenshot":"iVBORw0KGgo="}"#;
    let (status, body) = answer(call(false, "POST", "/feedback", good).await).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(body.starts_with(r#"{"feedback":{""#), "{body}");

    let large = "a".repeat(4 << 20);
    let cases = [
        (
            r#"{"extra":1}"#.to_owned(),
            StatusCode::BAD_REQUEST,
            "invalid JSON request",
        ),
        (
            "{} {}".to_owned(),
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ),
        (
            "null".to_owned(),
            StatusCode::BAD_REQUEST,
            "that feedback is not valid",
        ),
        (
            format!(r#"{{"message":"{large}"}}"#),
            StatusCode::PAYLOAD_TOO_LARGE,
            "attach a PNG or JPEG screenshot of 2 MB or less",
        ),
        (
            format!("{{}}{}", " ".repeat(4 << 20)),
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ),
        (
            format!("x{large}"),
            StatusCode::BAD_REQUEST,
            "invalid JSON request",
        ),
    ];
    for (sent, want, message) in cases {
        let (status, body) = answer(call(false, "POST", "/feedback", sent).await).await;
        assert_eq!(status, want, "{message}");
        assert_eq!(body, format!("{{\"error\":\"{message}\"}}\n"));
    }
}

#[tokio::test]
async fn the_admin_routes_answer_as_before() {
    let id = Uuid::new_v4();
    let (status, body) = answer(call(true, "GET", "/feedback?status=all", "").await).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.contains("status must be open or closed"));
    let (status, body) = answer(call(true, "GET", "/feedback?status=closed", "").await).await;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "{\"feedback\":[]}\n")
    );
    let (status, _) = answer(call(false, "GET", "/feedback", "").await).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, body) = answer(call(true, "POST", "/feedback/nope/resolve", "").await).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(body.contains("that feedback was not found"));
    let response = call(true, "POST", &format!("/feedback/{id}/resolve"), "").await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    let response = call(true, "GET", &format!("/feedback/{id}/screenshot"), "").await;
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/png");
    assert_eq!(response.headers()[header::CONTENT_LENGTH], "8");
    assert_eq!(
        response.headers()[header::CACHE_CONTROL],
        "private, no-store"
    );
}

#[tokio::test]
async fn feedback_is_saved_for_admins_only_and_closes_once() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(superuser) = testing::superuser_pool().await else {
        return;
    };
    let sender = testing::signed_up_account(&pool).await;
    let admin = testing::signed_up_account(&pool).await;
    sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
        .bind(admin)
        .bind(format!("{admin}@example.test"))
        .execute(&superuser)
        .await
        .unwrap();
    let store = Arc::new(PostgresFeedbackStore::new(pool.clone()));
    let service = FeedbackService::new(store.clone(), testing::proof_service(pool.clone()));

    let image = b"\x89PNG\r\n\x1a\nrest".to_vec();
    let receipt = service
        .send(
            sender,
            Submission {
                kind: KIND_BUG.to_owned(),
                step: STEP_CHECKOUT.to_owned(),
                message: "Photos stuck.".to_owned(),
                platform: PLATFORM_IOS.to_owned(),
                page: String::new(),
                screenshot: image.clone(),
            },
        )
        .await
        .unwrap();
    let plain = service.send(sender, valid()).await.unwrap();

    assert!(store.list(sender, true, 10).await.unwrap().is_empty());

    let listed = |items: &[Item], id: Uuid| items.iter().any(|item| item.id == id);
    assert!(listed(
        &service.list(admin, true).await.unwrap(),
        receipt.id
    ));
    let screenshot = service.screenshot(admin, receipt.id).await.unwrap();
    assert_eq!(screenshot.content_type, "image/png");
    assert_eq!(screenshot.data, image);
    assert!(matches!(
        service.screenshot(admin, plain.id).await,
        Err(Error::FeedbackNotFound)
    ));
    service.resolve(admin, receipt.id).await.unwrap();
    assert!(matches!(
        service.resolve(admin, receipt.id).await,
        Err(Error::FeedbackNotFound)
    ));
    assert!(listed(
        &service.list(admin, false).await.unwrap(),
        receipt.id
    ));
    service.resolve(admin, plain.id).await.unwrap();

    sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
        .bind(admin)
        .execute(&superuser)
        .await
        .unwrap();
}

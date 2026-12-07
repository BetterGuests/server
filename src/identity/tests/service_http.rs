use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{DateTime, Utc};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::reader::{MRZ_ALPHABET, MRZ_TOOL};
use super::super::service::document_key;
use super::super::*;
use super::{
    Fixture, MemoryObjects, ScriptedReader, TEST_SECRET, instant, storeless, synthetic_photo,
    years_from,
};

fn signed_request(
    secret: &[u8],
    method: &str,
    path: &str,
    account: Uuid,
    body: &[u8],
) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_vec()))
        .expect("request");
    sign(
        request.headers_mut(),
        method,
        path,
        secret,
        account,
        body,
        Utc::now(),
    )
    .expect("sign");
    request
}

async fn answer(routes: &Router, request: Request<Body>) -> (StatusCode, String) {
    let response = routes.clone().oneshot(request).await.expect("response");
    let status = response.status();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    (status, String::from_utf8_lossy(&body).into_owned())
}

fn routes(service: Service) -> Router {
    let verifier = Verifier::new(TEST_SECRET).expect("verifier");
    HttpHandler::new(Arc::new(service), Arc::new(verifier), None).router()
}

fn plain_request(path: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .body(Body::empty())
        .expect("request")
}

#[tokio::test]
async fn service_refuses_unsigned_or_replayed_requests() {
    let routes = routes(storeless(None));
    let account = Uuid::new_v4();
    let (status, body) = answer(&routes, plain_request("/internal/v1/status")).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body, "{\"error\":\"unauthorized\"}\n");

    let wrong = signed_request(
        b"another-secret-that-is-32-bytes-long!!",
        "GET",
        "/internal/v1/status",
        account,
        &[],
    );
    assert_eq!(answer(&routes, wrong).await.0, StatusCode::UNAUTHORIZED);

    let mut moved = signed_request(
        TEST_SECRET,
        "POST",
        "/internal/v1/sessions/claim",
        account,
        br#"{"token":"x"}"#,
    );
    *moved.uri_mut() = "/internal/v1/sessions".parse().expect("uri");
    assert_eq!(answer(&routes, moved).await.0, StatusCode::UNAUTHORIZED);

    let health = answer(&routes, plain_request("/health")).await;
    assert_eq!(health, (StatusCode::OK, String::new()));
}

#[tokio::test]
async fn unknown_routes_and_methods_answer_like_before() {
    let routes = routes(storeless(None));
    assert_eq!(
        answer(&routes, plain_request("/nope")).await,
        (StatusCode::NOT_FOUND, "404 page not found\n".to_owned())
    );
    assert_eq!(
        answer(&routes, plain_request("/internal/v1/sessions")).await,
        (
            StatusCode::METHOD_NOT_ALLOWED,
            "Method Not Allowed\n".to_owned()
        )
    );
}

#[tokio::test]
async fn bad_bodies_and_ids_are_refused_after_the_signature() {
    let routes = routes(storeless(None));
    let account = Uuid::new_v4();
    let call = async |method: &str, path: &str, body: &[u8]| {
        answer(
            &routes,
            signed_request(TEST_SECRET, method, path, account, body),
        )
        .await
    };
    let bad_json = (
        StatusCode::BAD_REQUEST,
        "{\"error\":\"invalid JSON request\"}\n".to_owned(),
    );
    for body in [&b"[true]"[..], b"{", b"", br#"{"token":"x","extra":1}"#] {
        assert_eq!(
            call("POST", "/internal/v1/sessions/claim", body).await,
            bad_json
        );
    }
    assert_eq!(
        call("POST", "/internal/v1/sessions/claim", b"{} {}").await,
        (
            StatusCode::BAD_REQUEST,
            "{\"error\":\"request body must contain one JSON object\"}\n".to_owned()
        )
    );
    assert_eq!(
        call("POST", "/internal/v1/sessions/claim", &[b' '; 16385])
            .await
            .0,
        StatusCode::PAYLOAD_TOO_LARGE
    );
    assert_eq!(
        call("GET", "/internal/v1/sessions/claim", &[]).await,
        (
            StatusCode::NOT_FOUND,
            "{\"error\":\"no ID check found\"}\n".to_owned()
        )
    );
    assert_eq!(
        call("POST", "/internal/v1/sessions", br#"{"consent":false}"#)
            .await
            .0,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    let oversized = vec![0; MAX_UPLOAD_BYTES + 1];
    assert_eq!(
        call("POST", "/internal/v1/sessions", &oversized).await,
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            "{\"error\":\"the photo is larger than 12 MB\"}\n".to_owned()
        )
    );
}

#[tokio::test]
async fn service_over_http_against_postgres() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let reader = ScriptedReader {
        passport: PassportFacts {
            read: true,
            mrz: Mrz {
                issuing_state: "CAN".into(),
                expires_on: Some(years_from(Utc::now(), 4)),
                ..Mrz::default()
            },
        },
        ..ScriptedReader::default()
    };
    let routes = routes(fixture.service(reader));
    let call = async |method: &str, path: &str, body: &[u8]| {
        answer(
            &routes,
            signed_request(TEST_SECRET, method, path, guest, body),
        )
        .await
    };
    let json = |body: &str| serde_json::from_str::<serde_json::Value>(body).expect("json");

    let naming = format!(
        r#"{{"consent":true,"policy_version":"{POLICY_VERSION}","account_id":"{}"}}"#,
        Uuid::new_v4()
    );
    assert_eq!(
        call("POST", "/internal/v1/sessions", naming.as_bytes())
            .await
            .0,
        StatusCode::BAD_REQUEST,
        "a body naming an account must be refused"
    );
    let consent = format!(r#"{{"consent":true,"policy_version":"{POLICY_VERSION}"}}"#);
    let (status, body) = call("POST", "/internal/v1/sessions", consent.as_bytes()).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let started = json(&body);
    assert!(
        started["handoff_token"]
            .as_str()
            .is_some_and(|token| !token.is_empty())
    );
    assert!(!body.contains(&guest.to_string()));
    let base = format!(
        "/internal/v1/sessions/{}",
        started["session"]["id"].as_str().expect("id")
    );
    let (status, body) = call(
        "PUT",
        &format!("{base}/documents/passport?document_type=passport"),
        &synthetic_photo(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call("POST", &format!("{base}/submit"), &[]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(json(&body)["state"], "manual_review");
    assert_eq!(json(&body)["issuing_country"], "CAN");
    assert_eq!(
        call("GET", "/internal/v1/reviews", &[]).await.0,
        StatusCode::FORBIDDEN
    );
    let (status, body) = call("GET", "/internal/v1/status", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.contains(r#""manual_review""#), "{body}");
}

#[derive(Default)]
struct FlakyObjects {
    inner: MemoryObjects,
    failing: AtomicBool,
}

#[async_trait]
impl Objects for FlakyObjects {
    async fn write(&self, key: &str, content_type: &str, data: &[u8]) -> anyhow::Result<()> {
        self.inner.write(key, content_type, data).await
    }

    async fn read(&self, key: &str, max_bytes: i64) -> anyhow::Result<Vec<u8>> {
        self.inner.read(key, max_bytes).await
    }

    async fn remove(&self, key: &str) -> anyhow::Result<()> {
        if self.failing.load(Ordering::SeqCst) {
            anyhow::bail!("bucket unavailable");
        }
        self.inner.remove(key).await
    }
}

#[derive(Default)]
struct WorkerStoreStub {
    candidates: Vec<DeletionCandidate>,
    marked: Mutex<Vec<Uuid>>,
}

#[async_trait]
impl DocumentMarker for WorkerStoreStub {
    async fn mark_deleted(&self, document_id: Uuid) -> Result<(), Error> {
        self.marked.lock().expect("marked").push(document_id);
        Ok(())
    }
}

#[async_trait]
impl WorkerStore for WorkerStoreStub {
    async fn close_stale(&self, _: std::time::Duration) -> Result<i32, Error> {
        Ok(0)
    }

    async fn documents_to_delete(&self, _: i32) -> Result<Vec<DeletionCandidate>, Error> {
        let marked = self.marked.lock().expect("marked");
        Ok(self
            .candidates
            .iter()
            .filter(|candidate| !marked.contains(&candidate.document_id))
            .cloned()
            .collect())
    }
}

#[tokio::test]
async fn worker_marks_photos_deleted_only_after_the_bucket_confirms() {
    let objects = Arc::new(FlakyObjects::default());
    objects.failing.store(true, Ordering::SeqCst);
    let key = document_key(Uuid::new_v4(), Uuid::new_v4());
    objects
        .write(&key, "image/jpeg", &[1])
        .await
        .expect("write");
    let store = Arc::new(WorkerStoreStub {
        candidates: vec![DeletionCandidate {
            document_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            object_key: key,
        }],
        ..WorkerStoreStub::default()
    });
    let worker = Worker::new(
        store.clone(),
        Some(objects.clone()),
        std::time::Duration::ZERO,
    );

    let report = worker.run_once().await.expect("failing bucket");
    assert_eq!(report.failed_deletes, 1);
    assert!(store.marked.lock().expect("marked").is_empty());
    objects.failing.store(false, Ordering::SeqCst);
    let report = worker.run_once().await.expect("retry");
    assert_eq!(report.deleted, 1);
    assert_eq!(store.marked.lock().expect("marked").len(), 1);
    assert_eq!(objects.inner.count(), 0);
}

struct ScriptedTool {
    output: String,
    called: Mutex<Vec<String>>,
}

#[async_trait]
impl ReaderTool for ScriptedTool {
    async fn run(&self, name: &str, arguments: &[String]) -> Result<Vec<u8>, Error> {
        let mut called = self.called.lock().expect("called");
        *called = vec![name.to_owned()];
        called.extend_from_slice(arguments);
        Ok(self.output.clone().into_bytes())
    }
}

fn fixed_now() -> DateTime<Utc> {
    instant(2026, 11, 29, 0)
}

#[tokio::test]
async fn passport_reader_uses_only_the_mrz_band() {
    let specimen = "P<UTOERIKSSON<<ANNA<MARIA<<<<<<<<<<<<<<<<<<<\nL898902C36UTO7408122F1204159ZE184226B<<<<<10\n";
    let tool = Arc::new(ScriptedTool {
        output: format!("noise line\n{specimen}"),
        called: Mutex::default(),
    });
    let reader = DocumentReader::with_tool(tool.clone(), fixed_now);
    let facts = reader
        .read_passport(&synthetic_photo())
        .await
        .expect("facts");
    assert!(facts.read && facts.mrz.checks_pass(), "{facts:?}");
    assert_eq!(facts.mrz.issuing_state, "UTO");
    let called = tool.called.lock().expect("called").clone();
    assert_eq!(called.first().map(String::as_str), Some(MRZ_TOOL));
    assert!(called.contains(&format!("tessedit_char_whitelist={MRZ_ALPHABET}")));
    let outcome = assess(
        DocumentType::Passport,
        &[],
        &LicenseFacts::default(),
        &facts,
        fixed_now(),
    );
    assert_eq!(outcome.reasons, [ReviewReason::DocumentExpired]);

    let unreadable = DocumentReader::with_tool(
        Arc::new(ScriptedTool {
            output: "no zone here".into(),
            called: Mutex::default(),
        }),
        fixed_now,
    );
    assert!(matches!(
        unreadable.read_passport(&synthetic_photo()).await,
        Err(Error::Unreadable)
    ));
}

#[tokio::test]
async fn replay_is_refused_across_replicas() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let account = fixture.account().await;
    let replica = || {
        Verifier::new(TEST_SECRET)
            .expect("verifier")
            .with_nonce_store(fixture.store.clone())
    };
    let request = signed_request(TEST_SECRET, "GET", "/internal/v1/status", account, &[]);
    let verify = async |verifier: Verifier| {
        verifier
            .verify("GET", "/internal/v1/status", request.headers(), &[])
            .await
    };
    verify(replica()).await.expect("first replica");
    assert!(matches!(verify(replica()).await, Err(Error::BadSignature)));
    fixture.store.forget_old_nonces().await.expect("forget");
}

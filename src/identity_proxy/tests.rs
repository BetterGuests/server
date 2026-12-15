use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Path, RawQuery, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use uuid::Uuid;

use super::*;
use crate::identity::Verifier;
use crate::web::MaybeUser;

const SECRET: &str = "0123456789abcdef0123456789abcdef-proxy-test";

fn config(values: &[(&str, &str)]) -> Result<Option<Config>, Error> {
    let values: HashMap<_, _> = values.iter().copied().collect();
    Config::from_lookup(|name| values.get(name).copied().unwrap_or_default().to_owned())
}

#[test]
fn config_only_accepts_private_or_tls_addresses() {
    assert!(config(&[]).expect("unset").is_none());
    for raw in [
        "http://identity-verification.railway.internal:8090",
        "http://localhost:8090",
        "https://identity.example.test",
    ] {
        let found = config(&[
            ("IDENTITY_SERVICE_URL", raw),
            ("IDENTITY_SERVICE_SECRET", SECRET),
        ]);
        assert_eq!(found.expect(raw).expect(raw).base_url, raw);
    }
    let with_url = |url: &'static str| {
        vec![
            ("IDENTITY_SERVICE_URL", url),
            ("IDENTITY_SERVICE_SECRET", SECRET),
        ]
    };
    for (name, values) in [
        (
            "public plain http",
            with_url("http://identity.example.test"),
        ),
        ("path", with_url("https://identity.example.test/api")),
        ("user info", with_url("https://a:b@identity.example.test")),
        (
            "short secret",
            vec![
                ("IDENTITY_SERVICE_URL", "http://localhost:8090"),
                ("IDENTITY_SERVICE_SECRET", "short"),
            ],
        ),
        (
            "secret without url",
            vec![("IDENTITY_SERVICE_SECRET", SECRET)],
        ),
        (
            "url without secret",
            vec![("IDENTITY_SERVICE_URL", "http://localhost:8090")],
        ),
        ("non-http scheme", with_url("file:///etc/passwd")),
        (
            "query in the url",
            with_url("https://identity.example.test?x=1"),
        ),
        (
            "railway lookalike",
            with_url("http://railway.internal.example.test"),
        ),
        ("backslash host", with_url("http://evil.test\\@localhost")),
        ("bad port", with_url("http://localhost:abc")),
    ] {
        assert!(config(&values).is_err(), "{name}: accepted");
    }
}

#[test]
fn the_secret_is_never_printed() {
    let found = config(&[
        ("IDENTITY_SERVICE_URL", "http://localhost:8090"),
        ("IDENTITY_SERVICE_SECRET", SECRET),
    ])
    .expect("config")
    .expect("enabled");
    assert!(!format!("{found:?}").contains("secret"));
}

struct Service {
    base_url: String,
    task: tokio::task::JoinHandle<()>,
}

impl Service {
    async fn start(router: Router) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("address").port();
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.expect("serve");
        });
        Self {
            base_url: format!("http://127.0.0.1:{port}"),
            task,
        }
    }

    async fn stop(&mut self) {
        self.task.abort();
        let _ = (&mut self.task).await;
    }

    fn client(&self) -> Client {
        let config = config(&[
            ("IDENTITY_SERVICE_URL", &self.base_url),
            ("IDENTITY_SERVICE_SECRET", SECRET),
        ])
        .expect("config")
        .expect("enabled");
        Client::new(config).expect("client")
    }

    fn handler(&self) -> State<Arc<HttpHandler>> {
        State(Arc::new(HttpHandler::new(self.client())))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.task.abort();
    }
}

type Log = Arc<Mutex<Vec<String>>>;

fn recording(log: &Log, content_type: &'static str, body: &'static [u8]) -> Router {
    let log = log.clone();
    Router::new().fallback(move |request: Request| {
        let log = log.clone();
        async move {
            log.lock()
                .expect("log")
                .push(format!("{} {}", request.method(), request.uri().path()));
            ([(header::CONTENT_TYPE, content_type)], body)
        }
    })
}

fn verifying(verifier: Verifier, log: Log) -> Router {
    let verifier = Arc::new(verifier);
    Router::new().fallback(move |request: Request| {
        let (verifier, log) = (verifier.clone(), log.clone());
        async move {
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, usize::MAX).await.expect("body");
            let target = parts.uri.path_and_query().expect("target").as_str();
            let verified = verifier
                .verify(parts.method.as_str(), target, &parts.headers, &body)
                .await;
            let Ok(account) = verified else {
                return StatusCode::UNAUTHORIZED.into_response();
            };
            log.lock().expect("log").push(format!("{account} {target}"));
            (
                [(header::CONTENT_TYPE, "text/html")],
                r#"{"state":"document_received"}"#,
            )
                .into_response()
        }
    })
}

fn verifier(secret: &str) -> Verifier {
    Verifier::new(secret.as_bytes()).expect("verifier")
}

fn settled(answer: Result<Response, Response>) -> Response {
    answer.unwrap_or_else(|refused| refused)
}

fn header_of<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn query(raw: &str) -> RawQuery {
    RawQuery(Some(raw.to_owned()))
}

fn photo() -> Body {
    Body::from(vec![0xFF, 0xD8, 0xFF])
}

#[tokio::test]
async fn forwards_signed_requests_for_the_signed_in_account() {
    let log = Log::default();
    let service = Service::start(verifying(verifier(SECRET), log.clone())).await;
    let (account, session_id) = (Uuid::new_v4(), Uuid::new_v4());
    let response = settled(
        upload(
            service.handler(),
            MaybeUser(Some(account)),
            Path(session_id.to_string()),
            query("side=back&document_type=state_id"),
            photo(),
        )
        .await,
    );
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        *log.lock().expect("log"),
        [format!(
            "{account} /internal/v1/sessions/{session_id}/documents/back?document_type=state_id"
        )]
    );
    assert_eq!(
        header_of(response.headers(), "content-type"),
        "application/json"
    );
    assert_eq!(header_of(response.headers(), "cache-control"), "no-store");
}

struct Names(&'static str, &'static str);

#[async_trait::async_trait]
impl NameSource for Names {
    async fn legal_name(&self, _: Uuid) -> anyhow::Result<(String, String)> {
        Ok((self.0.to_owned(), self.1.to_owned()))
    }
}

#[tokio::test]
async fn submit_signs_the_issuer_and_the_account_name() {
    let log = Log::default();
    let service = Service::start(verifying(verifier(SECRET), log.clone())).await;
    let (account, session_id) = (Uuid::new_v4(), Uuid::new_v4());
    let named = |first, last| {
        State(Arc::new(
            HttpHandler::new(service.client()).with_names(Arc::new(Names(first, last))),
        ))
    };
    let send = async |handler, raw: &str| {
        settled(
            submit(
                handler,
                MaybeUser(Some(account)),
                Path(session_id.to_string()),
                query(raw),
            )
            .await,
        )
        .status()
    };
    let status = send(
        named("Ana Mar\u{ed}a", "O'Neil+Lee"),
        "issuing_region=AZ&barcode=skip&account_first=Mallory",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        *log.lock().expect("log"),
        [format!(
            "{account} /internal/v1/sessions/{session_id}/submit?account_first=Ana+Mar%C3%ADa&account_last=O%27Neil%2BLee&barcode=skip&issuing_region=AZ"
        )]
    );
    assert_eq!(
        send(named("Ana", ""), "").await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(
        send(named("Ana", "Lee"), "issuing_region=az").await,
        StatusCode::UNPROCESSABLE_ENTITY
    );
    assert_eq!(log.lock().expect("log").len(), 1);
}

#[tokio::test]
async fn refuses_before_forwarding() {
    let log = Log::default();
    let service = Service::start(recording(&log, "application/json", b"{}")).await;
    let account = MaybeUser(Some(Uuid::new_v4()));

    let signed_out = settled(status(service.handler(), MaybeUser(None)).await);
    let bad_id = settled(
        submit(
            service.handler(),
            account,
            Path("../reviews".to_owned()),
            RawQuery(None),
        )
        .await,
    );
    let bad_side = settled(
        upload(
            service.handler(),
            account,
            Path(Uuid::new_v4().to_string()),
            query("side=signature&document_type=passport"),
            Body::empty(),
        )
        .await,
    );
    let bad_json = settled(start(service.handler(), account, Body::from("{not json")).await);
    let too_big = settled(
        start(
            service.handler(),
            account,
            Body::from(Bytes::from(vec![b' '; (16 << 10) + 1])),
        )
        .await,
    );

    assert_eq!(signed_out.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(bad_id.status(), StatusCode::NOT_FOUND);
    assert_eq!(bad_side.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_json.status(), StatusCode::BAD_REQUEST);
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert!(log.lock().expect("log").is_empty());
}

#[tokio::test]
async fn forwards_the_selfie_and_requirements_to_the_service() {
    let log = Log::default();
    let service = Service::start(recording(&log, "application/json", b"{}")).await;
    let account = MaybeUser(Some(Uuid::new_v4()));
    let session_id = Uuid::new_v4().to_string();

    settled(
        upload(
            service.handler(),
            account,
            Path(session_id.clone()),
            query("side=selfie&document_type=passport"),
            photo(),
        )
        .await,
    );
    settled(requirements(service.handler(), account, RawQuery(None)).await);
    let signed_out =
        settled(requirements(service.handler(), MaybeUser(None), RawQuery(None)).await);

    assert_eq!(
        *log.lock().expect("log"),
        [
            format!("PUT /internal/v1/sessions/{session_id}/documents/selfie"),
            "GET /internal/v1/requirements".to_owned(),
        ]
    );
    assert_eq!(signed_out.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn fails_closed_when_the_service_is_down_or_redirects() {
    let account = MaybeUser(Some(Uuid::new_v4()));
    let log = Log::default();
    let mut service = Service::start(recording(&log, "application/json", b"{}")).await;
    service.stop().await;
    let down = settled(status(service.handler(), account).await);
    assert_eq!(down.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body = axum::body::to_bytes(down.into_body(), usize::MAX)
        .await
        .expect("body");
    assert!(String::from_utf8_lossy(&body).contains("nothing was approved"));

    let elsewhere = Log::default();
    let other = Service::start(recording(&elsewhere, "application/json", b"{}")).await;
    let target = other.base_url.clone();
    let redirecting = Service::start(Router::new().fallback(move || {
        let target = target.clone();
        async move { Redirect::temporary(&target) }
    }))
    .await;
    let moved = settled(status(redirecting.handler(), account).await);
    assert!(elsewhere.lock().expect("log").is_empty());
    assert_eq!(moved.status(), StatusCode::TEMPORARY_REDIRECT);
}

#[tokio::test]
async fn review_routes_forward_only_well_formed_ids() {
    let log = Log::default();
    let service = Service::start(recording(&log, "image/jpeg", &[0xFF, 0xD8, 0xFF])).await;
    let reviewer = MaybeUser(Some(Uuid::new_v4()));
    let (session_id, document_id) = (Uuid::new_v4(), Uuid::new_v4());

    let shown = settled(
        review_photo(
            service.handler(),
            reviewer,
            Path((session_id.to_string(), document_id.to_string())),
        )
        .await,
    );
    assert_eq!(shown.status(), StatusCode::OK);
    for (name, value) in [
        ("content-type", "image/jpeg"),
        ("cache-control", "no-store"),
        ("x-content-type-options", "nosniff"),
        ("content-disposition", "inline"),
    ] {
        assert_eq!(header_of(shown.headers(), name), value, "{name}");
    }

    let traversal = settled(
        review_photo(
            service.handler(),
            reviewer,
            Path((session_id.to_string(), "../../sessions".to_owned())),
        )
        .await,
    );
    assert_eq!(traversal.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        *log.lock().expect("log"),
        [format!(
            "GET /internal/v1/reviews/{session_id}/documents/{document_id}"
        )]
    );
}

#[tokio::test]
async fn probe_proves_network_secret_and_service() {
    let log = Log::default();
    let healthy = Service::start(verifying(verifier(SECRET), log.clone())).await;
    healthy.client().probe().await.expect("healthy service");
    assert_eq!(
        *log.lock().expect("log"),
        [format!("{} /internal/v1/status", Uuid::nil())]
    );

    let mismatched = Service::start(verifying(
        verifier("another-secret-that-is-at-least-32-bytes"),
        Log::default(),
    ))
    .await;
    let failure = mismatched.client().probe().await.expect_err("wrong secret");
    assert!(failure.to_string().contains("401"), "{failure}");

    let mut down = Service::start(Router::new()).await;
    down.stop().await;
    let failure = down.client().probe().await.expect_err("stopped service");
    assert!(failure.to_string().contains("unreachable"), "{failure}");
}

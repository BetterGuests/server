use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use axum::routing::{get, post};
use tower::ServiceExt;
use uuid::Uuid;

use super::super::*;
use crate::web::CurrentUser;

#[derive(Clone, Copy)]
enum Failure {
    InvalidReport,
    InvalidDetails,
    OwnReport,
    TargetNotFound,
    AlreadyReported,
    NotAdmin,
    ReportNotFound,
    DatabaseDown,
}

#[derive(Default)]
struct Stub {
    failure: Mutex<Option<Failure>>,
    filed: Mutex<Option<(Uuid, Submission)>>,
    asked_open: Mutex<Vec<bool>>,
}

impl Stub {
    fn failing(failure: Failure) -> Arc<Self> {
        Arc::new(Self {
            failure: Mutex::new(Some(failure)),
            ..Self::default()
        })
    }

    fn check(&self) -> Result<(), Error> {
        Err(match *self.failure.lock().unwrap() {
            None => return Ok(()),
            Some(Failure::InvalidReport) => Error::InvalidReport,
            Some(Failure::InvalidDetails) => Error::InvalidDetails,
            Some(Failure::OwnReport) => Error::OwnReport,
            Some(Failure::TargetNotFound) => Error::TargetNotFound,
            Some(Failure::AlreadyReported) => Error::AlreadyReported,
            Some(Failure::NotAdmin) => Error::NotAdmin,
            Some(Failure::ReportNotFound) => Error::ReportNotFound,
            Some(Failure::DatabaseDown) => Error::AdminCheck("database down".into()),
        })
    }
}

#[async_trait]
impl Filer for Stub {
    async fn file(&self, reporter_id: Uuid, submission: Submission) -> Result<Receipt, Error> {
        *self.filed.lock().unwrap() = Some((reporter_id, submission));
        self.check().map(|()| Receipt {
            id: Uuid::new_v4(),
            ..Receipt::default()
        })
    }
}

#[async_trait]
impl Desk for Stub {
    async fn list(&self, _: Uuid, open: bool) -> Result<Vec<Report>, Error> {
        self.asked_open.lock().unwrap().push(open);
        self.check().map(|()| Vec::new())
    }

    async fn resolve(&self, _: Uuid, _: Uuid, _: Decision) -> Result<(), Error> {
        self.check()
    }
}

async fn call(
    stub: &Arc<Stub>,
    account: Option<Uuid>,
    method: Method,
    path: &str,
    body: &str,
) -> (StatusCode, String) {
    let app = Router::new()
        .route("/api/v1/reports", post(file_report))
        .route("/api/v1/admin/user-reports", get(list_reports))
        .route(
            "/api/v1/admin/user-reports/{report_id}/decision",
            post(resolve_report),
        )
        .with_state(Arc::new(ReportApi::new(stub.clone(), stub.clone())));
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .body(Body::from(body.to_owned()))
        .unwrap();
    if let Some(account) = account {
        request.extensions_mut().insert(CurrentUser(account));
    }
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let text = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, String::from_utf8(text.to_vec()).unwrap())
}

#[tokio::test]
async fn filing_takes_the_reporter_from_the_session_only() {
    let stub = Arc::new(Stub::default());
    let (reporter, listing) = (Uuid::new_v4(), Uuid::new_v4());
    let body = format!(
        r#"{{"target":"listing","reason":"scam","details":"Fake photos.","listing_id":"{listing}"}}"#
    );
    let path = "/api/v1/reports";

    let (signed_out, _) = call(&stub, None, Method::POST, path, &body).await;
    assert_eq!(signed_out, StatusCode::UNAUTHORIZED);
    let (filed, response) = call(&stub, Some(reporter), Method::POST, path, &body).await;
    assert_eq!(filed, StatusCode::CREATED, "{response}");
    let (by, submission) = stub.filed.lock().unwrap().clone().expect("filed");
    assert_eq!(by, reporter);
    assert_eq!(submission.listing_id, listing);
    assert_eq!(submission.reason, Reason::SCAM);

    let spoofed = format!(
        r#"{{"target":"listing","reason":"scam","details":"x","reporter_id":"{}"}}"#,
        Uuid::new_v4()
    );
    let (status, _) = call(&stub, Some(reporter), Method::POST, path, &spoofed).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn report_errors_map_to_status_codes() {
    let cases = [
        (Failure::InvalidReport, StatusCode::BAD_REQUEST),
        (Failure::InvalidDetails, StatusCode::BAD_REQUEST),
        (Failure::OwnReport, StatusCode::BAD_REQUEST),
        (Failure::TargetNotFound, StatusCode::NOT_FOUND),
        (Failure::AlreadyReported, StatusCode::CONFLICT),
        (Failure::DatabaseDown, StatusCode::INTERNAL_SERVER_ERROR),
    ];
    for (failure, want) in cases {
        let stub = Stub::failing(failure);
        let account = Some(Uuid::new_v4());
        let (status, body) = call(&stub, account, Method::POST, "/api/v1/reports", "{}").await;
        assert_eq!(status, want, "{body}");
        assert!(!body.contains("database"), "leaked: {body}");
    }
}

#[tokio::test]
async fn the_team_lists_open_or_closed_reports_and_others_see_nothing() {
    let stub = Arc::new(Stub::default());
    let account = Some(Uuid::new_v4());
    let path = "/api/v1/admin/user-reports";
    for target in [path.to_owned(), format!("{path}?status=closed")] {
        let (status, body) = call(&stub, account, Method::GET, &target, "").await;
        assert_eq!(status, StatusCode::OK, "{target}");
        assert_eq!(body, "{\"reports\":[]}\n");
    }
    assert_eq!(*stub.asked_open.lock().unwrap(), [true, false]);
    let (unknown, _) = call(
        &stub,
        account,
        Method::GET,
        &format!("{path}?status=all"),
        "",
    )
    .await;
    assert_eq!(unknown, StatusCode::BAD_REQUEST);
    *stub.failure.lock().unwrap() = Some(Failure::NotAdmin);
    let (status, _) = call(&stub, account, Method::GET, path, "").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn closing_a_report_returns_no_content() {
    let stub = Arc::new(Stub::default());
    let account = Some(Uuid::new_v4());
    let path = format!("/api/v1/admin/user-reports/{}/decision", Uuid::new_v4());
    let (status, body) = call(
        &stub,
        account,
        Method::POST,
        &path,
        r#"{"outcome":"dismissed","note":""}"#,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    *stub.failure.lock().unwrap() = Some(Failure::ReportNotFound);
    let (closed, _) = call(
        &stub,
        account,
        Method::POST,
        &path,
        r#"{"outcome":"dismissed"}"#,
    )
    .await;
    assert_eq!(closed, StatusCode::NOT_FOUND);
}

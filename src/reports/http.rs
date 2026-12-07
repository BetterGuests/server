use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Serialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::{Decision, Desk, Error, Filer, Receipt, Report, Submission};
use crate::messages::query_values;
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BODY_BYTES: usize = 32 << 10;

pub struct ReportApi {
    filer: Arc<dyn Filer>,
    desk: Arc<dyn Desk>,
}

impl ReportApi {
    pub fn new(filer: Arc<dyn Filer>, desk: Arc<dyn Desk>) -> Self {
        Self { filer, desk }
    }
}

type Api = State<Arc<ReportApi>>;

#[derive(Serialize)]
struct Filed {
    report: Receipt,
}

#[derive(Serialize)]
struct ReportList {
    reports: Vec<Report>,
}

async fn request_body<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    let invalid = || web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    let bytes = web::read_body(body, MAX_REQUEST_BODY_BYTES)
        .await
        .ok_or_else(invalid)?;
    let (request, rest) = web::decode_first(&bytes).ok_or_else(invalid)?;
    if !rest.is_empty() {
        return Err(web::error(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ));
    }
    Ok(request)
}

fn failed(error: Error) -> Response {
    let status = match error {
        Error::InvalidReport
        | Error::InvalidDetails
        | Error::OwnReport
        | Error::StayNotStarted
        | Error::InvalidDecision => StatusCode::BAD_REQUEST,
        Error::TargetNotFound | Error::ReportNotFound | Error::NotAdmin => StatusCode::NOT_FOUND,
        Error::AlreadyReported => StatusCode::CONFLICT,
        Error::AdminCheck(_) | Error::Database(..) => {
            tracing::error!(%error, "Report request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

pub async fn file_report(
    State(api): Api,
    CurrentUser(reporter_id): CurrentUser,
    body: Body,
) -> Response {
    let submission: Submission = match request_body(body).await {
        Ok(submission) => submission,
        Err(response) => return response,
    };
    match api.filer.file(reporter_id, submission).await {
        Ok(report) => web::json(StatusCode::CREATED, &Filed { report }),
        Err(error) => failed(error),
    }
}

pub async fn list_reports(
    State(api): Api,
    CurrentUser(admin_id): CurrentUser,
    RawQuery(query): RawQuery,
) -> Response {
    let status = query_values(query.as_deref().unwrap_or_default(), "status")
        .into_iter()
        .next()
        .unwrap_or_default();
    if !matches!(status.as_str(), "" | "open" | "closed") {
        return web::error(StatusCode::BAD_REQUEST, "status must be open or closed");
    }
    match api.desk.list(admin_id, status != "closed").await {
        Ok(reports) => web::json(StatusCode::OK, &ReportList { reports }),
        Err(error) => failed(error),
    }
}

pub async fn resolve_report(
    State(api): Api,
    CurrentUser(admin_id): CurrentUser,
    Path(report_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(report_id) = Uuid::parse_str(&report_id) else {
        return failed(Error::ReportNotFound);
    };
    let decision: Decision = match request_body(body).await {
        Ok(decision) => decision,
        Err(response) => return response,
    };
    match api.desk.resolve(admin_id, report_id, decision).await {
        Ok(()) => web::no_content(),
        Err(error) => failed(error),
    }
}

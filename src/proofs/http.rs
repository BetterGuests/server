use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::*;
use crate::web::{self, CurrentUser};

const MAX_BODY_BYTES: usize = 1 << 14;

pub struct ProofApi {
    hosts: Arc<dyn HostProofs>,
    admins: Arc<dyn AdminChecker>,
    queue: Arc<dyn ReviewQueue>,
}

impl ProofApi {
    pub fn new(
        hosts: Arc<dyn HostProofs>,
        admins: Arc<dyn AdminChecker>,
        queue: Arc<dyn ReviewQueue>,
    ) -> Self {
        Self {
            hosts,
            admins,
            queue,
        }
    }

    pub fn for_service(service: Arc<ProofService>) -> Self {
        Self::new(service.clone(), service.clone(), service)
    }
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UploadRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    content_type: String,
    #[serde(deserialize_with = "web::null_as_default")]
    size_bytes: i64,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RevokeRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OverturnRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    note: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DecisionRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    decision: String,
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

type Api = State<Arc<ProofApi>>;

pub async fn request_upload(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    respond(async {
        let listing_id = listing(&listing_id)?;
        let request: UploadRequest = decoded(body).await?;
        let ticket = api
            .hosts
            .request_upload(
                host_id,
                listing_id,
                &request.content_type,
                request.size_bytes,
            )
            .await
            .map_err(service_error)?;
        Ok(web::json(StatusCode::OK, &ticket))
    })
    .await
}

pub async fn submit(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
    body: Body,
) -> Response {
    respond(async {
        let listing_id = listing(&listing_id)?;
        let submission: Submission = decoded(body).await?;
        let proof = api
            .hosts
            .submit_authority(host_id, listing_id, submission)
            .await
            .map_err(service_error)?;
        Ok(web::json(StatusCode::CREATED, &proof))
    })
    .await
}

pub async fn status(
    State(api): Api,
    CurrentUser(host_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    respond(async {
        let listing_id = listing(&listing_id)?;
        let proof = api
            .hosts
            .status(host_id, listing_id)
            .await
            .map_err(service_error)?;
        Ok(web::json(
            StatusCode::OK,
            &serde_json::json!({ "proof": proof }),
        ))
    })
    .await
}

pub async fn me(State(api): Api, CurrentUser(account_id): CurrentUser) -> Response {
    match api.admins.is_admin(account_id).await {
        Ok(admin) => web::json(StatusCode::OK, &serde_json::json!({ "admin": admin })),
        Err(error) => service_error(error),
    }
}

#[derive(serde::Serialize)]
struct ProofList {
    proofs: Vec<ReviewItem>,
}

pub async fn list_for_review(
    State(api): Api,
    CurrentUser(admin_id): CurrentUser,
    RawQuery(query): RawQuery,
) -> Response {
    let items = match requested_status(query.as_deref().unwrap_or_default()).as_str() {
        APPROVED => api.queue.list_approved(admin_id).await,
        REJECTED => api.queue.list_rejected(admin_id).await,
        _ => api.queue.list_submitted(admin_id).await,
    };
    match items {
        Ok(proofs) => web::json(StatusCode::OK, &ProofList { proofs }),
        Err(error) => service_error(error),
    }
}

pub async fn decide(
    State(api): Api,
    CurrentUser(admin_id): CurrentUser,
    Path(proof_id): Path<String>,
    body: Body,
) -> Response {
    respond(async {
        let proof_id = proof(&proof_id)?;
        let request: DecisionRequest = decoded(body).await?;
        api.queue
            .decide(admin_id, proof_id, &request.decision, &request.reason)
            .await
            .map_err(service_error)?;
        Ok(web::json(
            StatusCode::OK,
            &serde_json::json!({ "id": proof_id, "decision": request.decision }),
        ))
    })
    .await
}

pub async fn revoke(
    State(api): Api,
    CurrentUser(admin_id): CurrentUser,
    Path(proof_id): Path<String>,
    body: Body,
) -> Response {
    respond(async {
        let proof_id = proof(&proof_id)?;
        let request: RevokeRequest = decoded(body).await?;
        api.queue
            .revoke(admin_id, proof_id, &request.reason)
            .await
            .map_err(service_error)?;
        Ok(done(proof_id))
    })
    .await
}

pub async fn overturn(
    State(api): Api,
    CurrentUser(admin_id): CurrentUser,
    Path(proof_id): Path<String>,
    body: Body,
) -> Response {
    respond(async {
        let proof_id = proof(&proof_id)?;
        let request: OverturnRequest = decoded(body).await?;
        api.queue
            .overturn(admin_id, proof_id, &request.note)
            .await
            .map_err(service_error)?;
        Ok(done(proof_id))
    })
    .await
}

pub async fn erase(
    State(api): Api,
    CurrentUser(admin_id): CurrentUser,
    Path(proof_id): Path<String>,
) -> Response {
    respond(async {
        let proof_id = proof(&proof_id)?;
        api.queue
            .erase(admin_id, proof_id)
            .await
            .map_err(service_error)?;
        Ok(done(proof_id))
    })
    .await
}

async fn respond(outcome: impl Future<Output = Result<Response, Response>>) -> Response {
    outcome.await.unwrap_or_else(|response| response)
}

fn done(proof_id: Uuid) -> Response {
    web::json(StatusCode::OK, &serde_json::json!({ "id": proof_id }))
}

fn listing(value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| web::error(StatusCode::NOT_FOUND, "listing not found"))
}

fn proof(value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| web::error(StatusCode::NOT_FOUND, "proof not found"))
}

async fn decoded<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    let invalid = || web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    let bytes = web::read_body(body, MAX_BODY_BYTES)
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

fn requested_status(query: &str) -> String {
    query
        .split('&')
        .filter(|pair| !pair.contains(';') && escapes_are_valid(pair))
        .filter_map(|pair| url::form_urlencoded::parse(pair.as_bytes()).next())
        .find(|(name, _)| name == "status")
        .map(|(_, value)| value.into_owned())
        .unwrap_or_default()
}

fn escapes_are_valid(pair: &str) -> bool {
    let mut bytes = pair.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%'
            && !(bytes.next().is_some_and(|high| high.is_ascii_hexdigit())
                && bytes.next().is_some_and(|low| low.is_ascii_hexdigit()))
        {
            return false;
        }
    }
    true
}

fn status_for(error: &Error) -> Option<StatusCode> {
    Some(match error {
        Error::DocumentRejected
        | Error::InvalidRelationship
        | Error::WrongDocument
        | Error::Attachments
        | Error::OwnerDetails
        | Error::Expiry
        | Error::InvalidDocument
        | Error::InvalidObjectKey
        | Error::NotUploaded
        | Error::InvalidDecision
        | Error::ReasonRequired
        | Error::NoteRequired => StatusCode::BAD_REQUEST,
        Error::AuthorityExpired
        | Error::NotRejected
        | Error::DocumentErased
        | Error::Superseded
        | Error::ProofPending
        | Error::NotAwaitingReview
        | Error::NotApproved => StatusCode::CONFLICT,
        Error::ListingNotFound | Error::ProofNotFound => StatusCode::NOT_FOUND,
        Error::NotListingOwner | Error::NotAdmin => StatusCode::FORBIDDEN,
        Error::UploadsDisabled => StatusCode::SERVICE_UNAVAILABLE,
        Error::Context(..) | Error::UnknownOutcome(..) | Error::Database(_) | Error::Seal(_) => {
            return None;
        }
    })
}

fn service_error(error: Error) -> Response {
    match status_for(&error) {
        Some(status) => web::error(status, &error.to_string()),
        None => {
            tracing::error!(%error, "property proof request failed");
            web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong")
        }
    }
}

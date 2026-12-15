use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{RawPathParams, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use futures_util::future::BoxFuture;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use uuid::Uuid;

use super::barcode_law::{is_license, valid_issuer};
use super::query::Query;
use super::store::MAX_QUEUE;
use super::{
    AccountName, Action, DecisionReason, DocumentType, Error, INVALID_TRANSITION_MESSAGE, Issuer,
    MAX_UPLOAD_BYTES, Quality, Service, Session, Side, State as SessionState, Verifier,
};
use crate::web;

const MAX_JSON_BYTES: usize = 16 << 10;

pub type ReadyCheck = Arc<dyn Fn() -> BoxFuture<'static, anyhow::Result<()>> + Send + Sync>;

pub struct HttpHandler {
    service: Arc<Service>,
    verifier: Arc<Verifier>,
    ready: Option<ReadyCheck>,
}

#[derive(Clone, Copy)]
enum Endpoint {
    Start,
    Claim,
    SessionStatus,
    Upload,
    Submit,
    Cancel,
    Latest,
    Requirements,
    Queue,
    ReviewItem,
    ReviewPhoto,
    Decide,
    Hold,
}

struct Signed {
    account: Uuid,
    body: Bytes,
    params: HashMap<String, String>,
    query: Query,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StartInput {
    #[serde(deserialize_with = "web::null_as_default")]
    consent: bool,
    #[serde(deserialize_with = "web::null_as_default")]
    policy_version: String,
    #[serde(deserialize_with = "web::null_as_default")]
    state: String,
    #[serde(deserialize_with = "web::null_as_default")]
    current_state: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ClaimInput {
    #[serde(deserialize_with = "web::null_as_default")]
    token: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct DecisionInput {
    #[serde(deserialize_with = "web::null_as_default")]
    action: String,
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct HoldInput {
    #[serde(deserialize_with = "web::null_as_default")]
    hold: bool,
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

#[derive(serde::Serialize)]
struct Uploaded {
    session: Session,
    quality: Quality,
}

fn decode_json<T: DeserializeOwned + Default>(body: &[u8]) -> Result<T, Response> {
    if body.len() > MAX_JSON_BYTES {
        return Err(web::error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request too large",
        ));
    }
    let invalid = || web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    let starts_like_an_object = body
        .iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .is_some_and(|&byte| byte == b'{' || byte == b'n');
    if !starts_like_an_object {
        return Err(invalid());
    }
    let mut values = serde_json::Deserializer::from_slice(body).into_iter::<Option<T>>();
    let value = values.next().ok_or_else(invalid)?.map_err(|_| invalid())?;
    let trailing = body[values.byte_offset()..]
        .iter()
        .find(|byte| !byte.is_ascii_whitespace());
    if trailing.is_some_and(|&byte| byte != b']' && byte != b'}') {
        return Err(web::error(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ));
    }
    Ok(value.unwrap_or_default())
}

fn failure(error: &Error) -> Response {
    let message = error.to_string();
    let (status, message) = match error {
        Error::NotFound => (StatusCode::NOT_FOUND, message),
        Error::NotReviewer | Error::OwnReview => (StatusCode::FORBIDDEN, message),
        Error::HandoffInvalid | Error::HandoffAccount => {
            (StatusCode::GONE, Error::HandoffInvalid.to_string())
        }
        Error::PassportOnly
        | Error::ConsentRequired
        | Error::PolicyOutdated
        | Error::FaceLocationRequired
        | Error::FaceAdultsOnly
        | Error::UnknownDocument
        | Error::WrongSide
        | Error::SidesMissing
        | Error::DecisionReason
        | Error::SideNotOffered
        | Error::BiometricConsent
        | Error::SelfieMissing
        | Error::UnsupportedImage
        | Error::ImageDimensions
        | Error::ImageCorrupt => (StatusCode::UNPROCESSABLE_ENTITY, message),
        Error::UploadTooLarge => (StatusCode::PAYLOAD_TOO_LARGE, message),
        Error::InvalidTransition(_) => {
            (StatusCode::CONFLICT, INVALID_TRANSITION_MESSAGE.to_owned())
        }
        Error::DocumentChanged | Error::DocumentsUnloaded => (StatusCode::CONFLICT, message),
        refused if refused.is_refused() => {
            (StatusCode::CONFLICT, INVALID_TRANSITION_MESSAGE.to_owned())
        }
        other => {
            tracing::error!(error_kind = other.kind(), "Identity request failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "the ID check couldn't finish; nothing was approved".to_owned(),
            )
        }
    };
    web::error(status, &message)
}

fn respond<T: serde::Serialize>(status: StatusCode, outcome: Result<T, Error>) -> Response {
    match outcome {
        Ok(value) => web::json(status, &value),
        Err(error) => failure(&error),
    }
}

fn path_id(signed: &Signed, name: &str) -> Result<Uuid, Response> {
    signed
        .params
        .get(name)
        .and_then(|value| Uuid::parse_str(value).ok())
        .ok_or_else(|| failure(&Error::NotFound))
}

fn issuer_from_query(query: &Query, required: bool) -> Result<Issuer, Response> {
    let region = query.get("issuing_region");
    if (region.is_empty() && required) || (!region.is_empty() && !valid_issuer(region)) {
        return Err(failure_issuer());
    }
    Ok(Issuer {
        region: region.to_owned(),
        skip_barcode: query.get("barcode") == "skip",
    })
}

fn failure_issuer() -> Response {
    web::error(
        StatusCode::UNPROCESSABLE_ENTITY,
        &Error::IssuerRequired.to_string(),
    )
}

async fn handle(
    handler: &HttpHandler,
    endpoint: Endpoint,
    signed: Signed,
) -> Result<Response, Response> {
    let service = &handler.service;
    let account = signed.account;
    Ok(match endpoint {
        Endpoint::Start => {
            let input: StartInput = decode_json(&signed.body)?;
            let started = service
                .start_at(
                    account,
                    input.consent,
                    &input.policy_version,
                    &input.state,
                    &input.current_state,
                )
                .await;
            respond(StatusCode::CREATED, started)
        }
        Endpoint::Claim => {
            let input: ClaimInput = decode_json(&signed.body)?;
            respond(StatusCode::OK, service.claim(account, &input.token).await)
        }
        Endpoint::SessionStatus => {
            let session_id = path_id(&signed, "session_id")?;
            respond(StatusCode::OK, service.status(account, session_id).await)
        }
        Endpoint::Latest => match service.latest(account).await {
            Err(Error::NotFound) => web::json(
                StatusCode::OK,
                &json!({ "state": SessionState::NotStarted }),
            ),
            found => respond(StatusCode::OK, found),
        },
        Endpoint::Requirements => web::json(
            StatusCode::OK,
            &service.requirements(signed.query.get("state")),
        ),
        Endpoint::Upload => {
            let session_id = path_id(&signed, "session_id")?;
            let kind = DocumentType::parse(signed.query.get("document_type"))
                .unwrap_or(DocumentType::Unknown);
            let issuer = issuer_from_query(&signed.query, is_license(Some(kind)))?;
            let side = signed
                .params
                .get("side")
                .and_then(|side| Side::parse(side))
                .unwrap_or(Side::Unknown);
            let uploaded = service
                .upload(account, session_id, kind, side, signed.body, Some(issuer))
                .await
                .map(|(session, quality)| Uploaded { session, quality });
            respond(StatusCode::OK, uploaded)
        }
        Endpoint::Submit => {
            let session_id = path_id(&signed, "session_id")?;
            let current = service
                .status(account, session_id)
                .await
                .map_err(|error| failure(&error))?;
            let issuer = issuer_from_query(&signed.query, is_license(current.document_type))?;
            let name = AccountName {
                first: signed.query.get("account_first").to_owned(),
                last: signed.query.get("account_last").to_owned(),
            };
            respond(
                StatusCode::OK,
                service.submit(account, session_id, issuer, name).await,
            )
        }
        Endpoint::Cancel => {
            let session_id = path_id(&signed, "session_id")?;
            respond(StatusCode::OK, service.cancel(account, session_id).await)
        }
        Endpoint::Queue => respond(
            StatusCode::OK,
            service
                .review_queue(account, MAX_QUEUE)
                .await
                .map(|queue| json!({ "reviews": queue })),
        ),
        Endpoint::ReviewItem => {
            let session_id = path_id(&signed, "session_id")?;
            respond(
                StatusCode::OK,
                service.review_item(account, session_id).await,
            )
        }
        Endpoint::ReviewPhoto => {
            let session_id = path_id(&signed, "session_id")?;
            let document_id = path_id(&signed, "document_id")?;
            let photo = service
                .review_photo(account, session_id, document_id)
                .await
                .map_err(|error| failure(&error))?;
            (
                StatusCode::OK,
                [
                    (header::CONTENT_TYPE, "image/jpeg"),
                    (header::CONTENT_DISPOSITION, "inline"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                photo,
            )
                .into_response()
        }
        Endpoint::Decide => {
            let session_id = path_id(&signed, "session_id")?;
            let input: DecisionInput = decode_json(&signed.body)?;
            let action = match input.action.as_str() {
                "approve" => Action::Approve,
                "reject" => Action::Reject,
                "revoke" => Action::Revoke,
                _ => {
                    return Err(web::error(
                        StatusCode::BAD_REQUEST,
                        "action must be approve, reject or revoke",
                    ));
                }
            };
            let reason = DecisionReason::parse(&input.reason).unwrap_or(DecisionReason::Unknown);
            respond(
                StatusCode::OK,
                service.decide(account, session_id, action, reason).await,
            )
        }
        Endpoint::Hold => {
            let session_id = path_id(&signed, "session_id")?;
            let input: HoldInput = decode_json(&signed.body)?;
            let held = service
                .set_legal_hold(account, session_id, input.hold, &input.reason)
                .await
                .map(|()| json!({ "held": input.hold }));
            respond(StatusCode::OK, held)
        }
    })
}

async fn authenticate(
    handler: Arc<HttpHandler>,
    endpoint: Endpoint,
    params: HashMap<String, String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let body = web::read_body(body, MAX_UPLOAD_BYTES + 1)
        .await
        .filter(|body| body.len() <= MAX_UPLOAD_BYTES);
    let Some(body) = body else {
        return no_store(failure(&Error::UploadTooLarge));
    };
    let request_uri = parts
        .uri
        .path_and_query()
        .map_or("/", |path_and_query| path_and_query.as_str());
    let verified = handler
        .verifier
        .verify(parts.method.as_str(), request_uri, &parts.headers, &body)
        .await;
    let Ok(account) = verified else {
        tracing::warn!(
            path = parts.uri.path(),
            "Refused an unsigned identity request"
        );
        return no_store(web::error(StatusCode::UNAUTHORIZED, "unauthorized"));
    };
    let signed = Signed {
        account,
        body,
        params,
        query: Query::parse(parts.uri.query()),
    };
    let response = handle(&handler, endpoint, signed)
        .await
        .unwrap_or_else(|refused| refused);
    no_store(response)
}

fn no_store(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

#[derive(Clone, Copy)]
struct SignedHandler(Endpoint);

impl axum::handler::Handler<(), Arc<HttpHandler>> for SignedHandler {
    type Future = BoxFuture<'static, Response>;

    fn call(self, request: Request, handler: Arc<HttpHandler>) -> Self::Future {
        Box::pin(async move {
            let (mut parts, body) = request.into_parts();
            let params =
                <RawPathParams as axum::extract::FromRequestParts<()>>::from_request_parts(
                    &mut parts,
                    &(),
                )
                .await
                .map(|params| {
                    params
                        .iter()
                        .map(|(name, value)| (name.to_owned(), value.to_owned()))
                        .collect()
                })
                .unwrap_or_default();
            authenticate(handler, self.0, params, Request::from_parts(parts, body)).await
        })
    }
}

async fn readiness(State(handler): State<Arc<HttpHandler>>) -> StatusCode {
    if let Some(ready) = &handler.ready
        && ready().await.is_err()
    {
        return StatusCode::SERVICE_UNAVAILABLE;
    }
    StatusCode::OK
}

fn plain(status: StatusCode, message: &'static str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        Body::from(message),
    )
        .into_response()
}

impl HttpHandler {
    pub fn new(service: Arc<Service>, verifier: Arc<Verifier>, ready: Option<ReadyCheck>) -> Self {
        Self {
            service,
            verifier,
            ready,
        }
    }

    pub fn router(self) -> Router {
        use Endpoint as E;
        Router::new()
            .route("/health", get(|| async { StatusCode::OK }))
            .route("/ready", get(readiness))
            .route("/internal/v1/sessions", post(SignedHandler(E::Start)))
            .route(
                "/internal/v1/sessions/claim",
                post(SignedHandler(E::Claim)).get(SignedHandler(E::SessionStatus)),
            )
            .route(
                "/internal/v1/sessions/{session_id}",
                get(SignedHandler(E::SessionStatus)),
            )
            .route(
                "/internal/v1/sessions/{session_id}/documents/{side}",
                put(SignedHandler(E::Upload)),
            )
            .route(
                "/internal/v1/sessions/{session_id}/submit",
                post(SignedHandler(E::Submit)),
            )
            .route(
                "/internal/v1/sessions/{session_id}/cancel",
                post(SignedHandler(E::Cancel)),
            )
            .route("/internal/v1/status", get(SignedHandler(E::Latest)))
            .route(
                "/internal/v1/requirements",
                get(SignedHandler(E::Requirements)),
            )
            .route("/internal/v1/reviews", get(SignedHandler(E::Queue)))
            .route(
                "/internal/v1/reviews/{session_id}",
                get(SignedHandler(E::ReviewItem)),
            )
            .route(
                "/internal/v1/reviews/{session_id}/documents/{document_id}",
                get(SignedHandler(E::ReviewPhoto)),
            )
            .route(
                "/internal/v1/reviews/{session_id}/decision",
                post(SignedHandler(E::Decide)),
            )
            .route(
                "/internal/v1/reviews/{session_id}/hold",
                post(SignedHandler(E::Hold)),
            )
            .fallback(|| async { plain(StatusCode::NOT_FOUND, "404 page not found\n") })
            .method_not_allowed_fallback(|| async {
                plain(StatusCode::METHOD_NOT_ALLOWED, "Method Not Allowed\n")
            })
            .with_state(Arc::new(self))
    }
}

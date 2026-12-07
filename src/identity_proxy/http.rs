use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{Body, Bytes};
use axum::extract::{Path, RawQuery, State};
use axum::http::{Method, StatusCode};
use axum::response::Response;
use uuid::Uuid;

use super::Client;
use super::proxy::unavailable;
use crate::identity::query::{Query, encode};
use crate::identity::{Error as IdentityError, MAX_UPLOAD_BYTES};
use crate::web::{self, MaybeUser};

const MAX_JSON_BYTES: usize = 16 << 10;
const MAX_NAME_BYTES: usize = 100;
const SIDES: [&str; 4] = ["front", "back", "passport", "selfie"];
const KINDS: [&str; 3] = ["drivers_license", "state_id", "passport"];

#[async_trait]
pub trait NameSource: Send + Sync {
    async fn legal_name(&self, account_id: Uuid) -> anyhow::Result<(String, String)>;
}

pub struct HttpHandler {
    client: Client,
    names: Option<Arc<dyn NameSource>>,
}

type Handler = State<Arc<HttpHandler>>;
type Answer = Result<Response, Response>;

impl HttpHandler {
    pub fn new(client: Client) -> Self {
        Self {
            client,
            names: None,
        }
    }

    pub fn with_names(mut self, names: Arc<dyn NameSource>) -> Self {
        self.names = Some(names);
        self
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    async fn get(&self, account: Uuid, path: &str) -> Response {
        self.client
            .forward(account, Method::GET, path, "", Bytes::new())
            .await
    }

    async fn post(&self, account: Uuid, path: &str, body: Bytes) -> Response {
        self.client
            .forward(account, Method::POST, path, "", body)
            .await
    }
}

fn signed_in(user: MaybeUser) -> Result<Uuid, Response> {
    user.0
        .ok_or_else(|| web::error(StatusCode::UNAUTHORIZED, "sign in to verify your ID"))
}

fn identifier(value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value)
        .map_err(|_| web::error(StatusCode::NOT_FOUND, &IdentityError::NotFound.to_string()))
}

fn session_path(session_id: &str, suffix: &str) -> Result<String, Response> {
    Ok(format!(
        "/internal/v1/sessions/{}{suffix}",
        identifier(session_id)?
    ))
}

fn review_path(session_id: &str, suffix: &str) -> Result<String, Response> {
    Ok(format!(
        "/internal/v1/reviews/{}{suffix}",
        identifier(session_id)?
    ))
}

async fn read_json(body: Body) -> Result<Bytes, Response> {
    let body = web::read_body(body, MAX_JSON_BYTES)
        .await
        .ok_or_else(|| web::error(StatusCode::PAYLOAD_TOO_LARGE, "request too large"))?;
    serde_json::from_slice::<serde::de::IgnoredAny>(&body)
        .map_err(|_| web::error(StatusCode::BAD_REQUEST, "invalid JSON request"))?;
    Ok(body)
}

fn copy_issuer<'a>(query: &'a Query, pairs: &mut Vec<(&'a str, &'a str)>) -> Result<(), Response> {
    let issuer = query.get("issuing_region");
    if !issuer.is_empty() {
        if issuer.len() != 2 || !issuer.bytes().all(|byte| byte.is_ascii_uppercase()) {
            return Err(web::error(
                StatusCode::UNPROCESSABLE_ENTITY,
                &IdentityError::IssuerRequired.to_string(),
            ));
        }
        pairs.push(("issuing_region", issuer));
    }
    if query.get("barcode") == "skip" {
        pairs.push(("barcode", "skip"));
    }
    Ok(())
}

pub async fn start(State(handler): Handler, user: MaybeUser, body: Body) -> Answer {
    let account = signed_in(user)?;
    let body = read_json(body).await?;
    Ok(handler.post(account, "/internal/v1/sessions", body).await)
}

pub async fn claim(State(handler): Handler, user: MaybeUser, body: Body) -> Answer {
    let account = signed_in(user)?;
    let body = read_json(body).await?;
    Ok(handler
        .post(account, "/internal/v1/sessions/claim", body)
        .await)
}

pub async fn session_status(
    State(handler): Handler,
    user: MaybeUser,
    Path(session_id): Path<String>,
) -> Answer {
    let account = signed_in(user)?;
    let path = session_path(&session_id, "")?;
    Ok(handler.get(account, &path).await)
}

pub async fn status(State(handler): Handler, user: MaybeUser) -> Answer {
    let account = signed_in(user)?;
    Ok(handler.get(account, "/internal/v1/status").await)
}

pub async fn requirements(
    State(handler): Handler,
    user: MaybeUser,
    RawQuery(raw): RawQuery,
) -> Answer {
    let account = signed_in(user)?;
    let query = Query::parse(raw.as_deref());
    let state = query.get("state");
    let forwarded = if state.len() == 2 {
        encode(&[("state", state)])
    } else {
        String::new()
    };
    Ok(handler
        .client
        .forward(
            account,
            Method::GET,
            "/internal/v1/requirements",
            &forwarded,
            Bytes::new(),
        )
        .await)
}

pub async fn upload(
    State(handler): Handler,
    user: MaybeUser,
    Path(session_id): Path<String>,
    RawQuery(raw): RawQuery,
    body: Body,
) -> Answer {
    let account = signed_in(user)?;
    let query = Query::parse(raw.as_deref());
    let (side, kind) = (query.get("side"), query.get("document_type"));
    if !SIDES.contains(&side) || !KINDS.contains(&kind) {
        return Err(web::error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "choose a document type and side",
        ));
    }
    let path = session_path(&session_id, &format!("/documents/{side}"))?;
    let body = web::read_body(body, MAX_UPLOAD_BYTES)
        .await
        .ok_or_else(|| {
            web::error(
                StatusCode::PAYLOAD_TOO_LARGE,
                &IdentityError::UploadTooLarge.to_string(),
            )
        })?;
    let mut pairs = vec![("document_type", kind)];
    copy_issuer(&query, &mut pairs)?;
    Ok(handler
        .client
        .forward(account, Method::PUT, &path, &encode(&pairs), body)
        .await)
}

pub async fn submit(
    State(handler): Handler,
    user: MaybeUser,
    Path(session_id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Answer {
    let account = signed_in(user)?;
    let path = session_path(&session_id, "/submit")?;
    let query = Query::parse(raw.as_deref());
    let mut pairs = Vec::new();
    copy_issuer(&query, &mut pairs)?;
    let name = match &handler.names {
        Some(names) => {
            let (first, last) = names
                .legal_name(account)
                .await
                .map_err(|_| unavailable("account name"))?;
            let unusable = |name: &str| name.is_empty() || name.len() > MAX_NAME_BYTES;
            if unusable(&first) || unusable(&last) {
                return Err(web::error(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "add your first and last name to your account, then check your ID",
                ));
            }
            Some((first, last))
        }
        None => None,
    };
    if let Some((first, last)) = &name {
        pairs.push(("account_first", first));
        pairs.push(("account_last", last));
    }
    Ok(handler
        .client
        .forward(account, Method::POST, &path, &encode(&pairs), Bytes::new())
        .await)
}

pub async fn cancel(
    State(handler): Handler,
    user: MaybeUser,
    Path(session_id): Path<String>,
) -> Answer {
    let account = signed_in(user)?;
    let path = session_path(&session_id, "/cancel")?;
    Ok(handler.post(account, &path, Bytes::new()).await)
}

pub async fn review_queue(State(handler): Handler, user: MaybeUser) -> Answer {
    let account = signed_in(user)?;
    Ok(handler.get(account, "/internal/v1/reviews").await)
}

pub async fn review_item(
    State(handler): Handler,
    user: MaybeUser,
    Path(session_id): Path<String>,
) -> Answer {
    let account = signed_in(user)?;
    let path = review_path(&session_id, "")?;
    Ok(handler.get(account, &path).await)
}

pub async fn review_photo(
    State(handler): Handler,
    user: MaybeUser,
    Path((session_id, document_id)): Path<(String, String)>,
) -> Answer {
    let account = signed_in(user)?;
    let document_id = identifier(&document_id)?;
    let path = review_path(&session_id, &format!("/documents/{document_id}"))?;
    Ok(handler.get(account, &path).await)
}

pub async fn legal_hold(
    State(handler): Handler,
    user: MaybeUser,
    Path(session_id): Path<String>,
    body: Body,
) -> Answer {
    let account = signed_in(user)?;
    let path = review_path(&session_id, "/hold")?;
    let body = read_json(body).await?;
    Ok(handler.post(account, &path, body).await)
}

pub async fn decide(
    State(handler): Handler,
    user: MaybeUser,
    Path(session_id): Path<String>,
    body: Body,
) -> Answer {
    let account = signed_in(user)?;
    let path = review_path(&session_id, "/decision")?;
    let body = read_json(body).await?;
    Ok(handler.post(account, &path, body).await)
}

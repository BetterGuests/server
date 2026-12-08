use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use uuid::Uuid;

use super::{AuthError, AuthService, is_agent_token};
use crate::middleware::loggable_path;
use crate::web::{self, CurrentUser, FromAgentTool};

const BANNED_CODE: &str = "account_banned";

#[derive(Serialize)]
struct Refusal<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'a str>,
    error: &'a str,
}

pub type AgentAllowlist = fn(method: &str, path: &str) -> bool;

#[derive(Clone)]
pub struct Authenticator {
    service: Arc<AuthService>,
    agent_allowed: Option<AgentAllowlist>,
}

impl Authenticator {
    pub fn new(service: Arc<AuthService>) -> Self {
        Self {
            service,
            agent_allowed: None,
        }
    }

    pub fn with_agent_allowlist(mut self, allowed: AgentAllowlist) -> Self {
        self.agent_allowed = Some(allowed);
        self
    }

    fn agent_refused(&self, request: &Request) -> bool {
        if !is_agent_token(authorization(request)) {
            return false;
        }
        let allowed = self
            .agent_allowed
            .is_some_and(|allowed| allowed(request.method().as_str(), request.uri().path()));
        let writes_around_the_tools =
            !request.method().is_safe() && request.extensions().get::<FromAgentTool>().is_none();
        !allowed || writes_around_the_tools
    }
}

fn authorization(request: &Request) -> &str {
    request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn remote_address(request: &Request) -> String {
    request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|peer| peer.0.to_string())
        .unwrap_or_default()
}

async fn signed_in(mut request: Request, next: Next, account_id: Uuid) -> Response {
    request.extensions_mut().insert(CurrentUser(account_id));
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("private, no-store"));
    response
}

fn refusal(status: StatusCode, body: &Refusal<'_>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(body),
    )
        .into_response()
}

fn refused(status: StatusCode, error: &str) -> Response {
    refusal(status, &Refusal { code: None, error })
}

pub async fn require_sign_in(
    State(auth): State<Authenticator>,
    request: Request,
    next: Next,
) -> Response {
    if auth.agent_refused(&request) {
        return refused(
            StatusCode::FORBIDDEN,
            "this token cannot be used for this request",
        );
    }
    let header = authorization(&request).to_owned();
    match auth.service.authenticate(&header).await {
        Ok(account_id) => signed_in(request, next, account_id).await,
        Err(error @ AuthError::Unauthenticated(_)) => {
            tracing::warn!(
                %error,
                method = %request.method(),
                path = loggable_path(request.uri().path()),
                remote_addr = remote_address(&request),
                "Authentication rejected"
            );
            refused(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED)
        }
        Err(AuthError::Banned) => refusal(
            StatusCode::FORBIDDEN,
            &Refusal {
                code: Some(BANNED_CODE),
                error: &AuthError::Banned.to_string(),
            },
        ),
        Err(error) => {
            tracing::error!(%error, "Authenticate request");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not authenticate request",
            )
        }
    }
}

pub async fn optional_sign_in(
    State(auth): State<Authenticator>,
    request: Request,
    next: Next,
) -> Response {
    if authorization(&request).is_empty() || auth.agent_refused(&request) {
        return next.run(request).await;
    }
    let header = authorization(&request).to_owned();
    match auth.service.authenticate(&header).await {
        Ok(account_id) => signed_in(request, next, account_id).await,
        Err(AuthError::Unauthenticated(_) | AuthError::Banned) => next.run(request).await,
        Err(error) => {
            tracing::error!(%error, "Authenticate optional request");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not authenticate request",
            )
        }
    }
}

#[cfg(test)]
mod tests;

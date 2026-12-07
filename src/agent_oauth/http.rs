use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::go_url::{GoUrl, QueryValues};
use super::{AgentOAuthService, AuthorizeRequest, Error, SCOPE, go_json};
use crate::web::{self, MaybeUser};

const MAX_BODY_BYTES: usize = 1 << 16;
const FORM_MEDIA_TYPE: &str = "application/x-www-form-urlencoded";

pub struct OAuthServer {
    service: Arc<AgentOAuthService>,
    api: String,
    web: String,
}

impl OAuthServer {
    pub fn new(service: Arc<AgentOAuthService>, api_url: &str, web_url: &str) -> Self {
        Self {
            service,
            api: api_url.trim_end_matches('/').to_owned(),
            web: web_url.trim_end_matches('/').to_owned(),
        }
    }

    pub fn resource_metadata_url(&self) -> String {
        format!("{}/.well-known/oauth-protected-resource", self.api)
    }

    pub fn service(&self) -> &Arc<AgentOAuthService> {
        &self.service
    }
}

fn write_json<T: Serialize + ?Sized>(status: StatusCode, body: &T) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(body),
    )
        .into_response()
}

fn failure(status: StatusCode, message: &str) -> Response {
    write_json(status, &json!({ "error": message }))
}

fn oauth_error(status: StatusCode, code: &str, description: &str) -> Response {
    write_json(
        status,
        &json!({ "error": code, "error_description": description }),
    )
}

pub async fn protected_resource(State(server): State<Arc<OAuthServer>>) -> Response {
    write_json(
        StatusCode::OK,
        &json!({
            "resource": format!("{}/mcp", server.api),
            "authorization_servers": [server.api],
            "scopes_supported": [SCOPE],
            "bearer_methods_supported": ["header"],
            "resource_name": "BetterGuests",
        }),
    )
}

pub async fn server_metadata(State(server): State<Arc<OAuthServer>>) -> Response {
    let api = &server.api;
    write_json(
        StatusCode::OK,
        &json!({
            "issuer": api,
            "authorization_endpoint": format!("{api}/oauth/authorize"),
            "token_endpoint": format!("{api}/oauth/token"),
            "registration_endpoint": format!("{api}/oauth/register"),
            "response_types_supported": ["code"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "code_challenge_methods_supported": ["S256"],
            "token_endpoint_auth_methods_supported": ["none"],
            "scopes_supported": [SCOPE],
        }),
    )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Registration {
    #[serde(deserialize_with = "web::null_as_default")]
    client_name: String,
    #[serde(deserialize_with = "web::null_as_default")]
    redirect_uris: Vec<Option<String>>,
}

pub async fn register(State(server): State<Arc<OAuthServer>>, body: Body) -> Response {
    let Some(request) = web::read_body(body, MAX_BODY_BYTES)
        .await
        .and_then(|bytes| go_json::first_object::<Registration>(&bytes))
    else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "invalid JSON",
        );
    };
    let redirect_uris = request
        .redirect_uris
        .into_iter()
        .map(Option::unwrap_or_default)
        .collect();
    match server
        .service
        .register_client(&request.client_name, redirect_uris)
        .await
    {
        Ok(client) => write_json(
            StatusCode::CREATED,
            &json!({
                "client_id": client.id,
                "client_name": client.name,
                "redirect_uris": client.redirect_uris,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
            }),
        ),
        Err(Error::InvalidRequest) => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "client_name and https redirect_uris are required",
        ),
        Err(error) => {
            tracing::error!(%error, "register oauth client");
            oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "could not register",
            )
        }
    }
}

fn authorize_request(values: &QueryValues) -> AuthorizeRequest {
    AuthorizeRequest {
        client_id: values.get("client_id"),
        redirect_uri: values.get("redirect_uri"),
        code_challenge: values.get("code_challenge"),
        code_challenge_method: values.get("code_challenge_method"),
        response_type: values.get("response_type"),
    }
}

fn plain_error(status: StatusCode, message: &str) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        format!("{message}\n"),
    )
        .into_response()
}

fn hex_escape_non_ascii(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii() {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02x}")
            }
        })
        .collect()
}

fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

fn found(method: &Method, location: &str) -> Response {
    let Ok(header_value) = HeaderValue::from_str(&hex_escape_non_ascii(location)) else {
        return plain_error(StatusCode::INTERNAL_SERVER_ERROR, "invalid redirect");
    };
    let mut response = StatusCode::FOUND.into_response();
    if method == Method::GET || method == Method::HEAD {
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    if method == Method::GET {
        *response.body_mut() = Body::from(format!(
            "<a href=\"{}\">Found</a>.\n\n",
            html_escape(location)
        ));
    }
    response
        .headers_mut()
        .insert(header::LOCATION, header_value);
    response
}

pub async fn authorize(
    State(server): State<Arc<OAuthServer>>,
    method: Method,
    RawQuery(query): RawQuery,
) -> Response {
    let query = query.unwrap_or_default();
    let request = authorize_request(&QueryValues::parse(&query));
    if server.service.validate(&request).await.is_err() {
        return plain_error(
            StatusCode::BAD_REQUEST,
            "This sign-in link is not valid. Go back to the app and try connecting again.",
        );
    }
    found(&method, &format!("{}/oauth/consent?{query}", server.web))
}

pub async fn describe(
    State(server): State<Arc<OAuthServer>>,
    RawQuery(query): RawQuery,
) -> Response {
    let request = authorize_request(&QueryValues::parse(&query.unwrap_or_default()));
    let Ok(client) = server.service.validate(&request).await else {
        return failure(StatusCode::BAD_REQUEST, "invalid authorization request");
    };
    let host = GoUrl::parse(&request.redirect_uri)
        .map(|url| String::from_utf8_lossy(&url.host).into_owned())
        .unwrap_or_default();
    write_json(
        StatusCode::OK,
        &json!({ "client_name": client.name, "redirect_host": host }),
    )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ConsentAnswer {
    #[serde(deserialize_with = "web::null_as_default")]
    client_id: String,
    #[serde(deserialize_with = "web::null_as_default")]
    redirect_uri: String,
    #[serde(deserialize_with = "web::null_as_default")]
    code_challenge: String,
    #[serde(deserialize_with = "web::null_as_default")]
    code_challenge_method: String,
    #[serde(deserialize_with = "web::null_as_default")]
    response_type: String,
    #[serde(deserialize_with = "web::null_as_default")]
    state: String,
    #[serde(deserialize_with = "web::null_as_default")]
    approve: bool,
}

pub async fn consent(
    State(server): State<Arc<OAuthServer>>,
    MaybeUser(account_id): MaybeUser,
    body: Body,
) -> Response {
    let Some(account_id) = account_id else {
        return failure(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    let Some(answer) = web::read_body(body, MAX_BODY_BYTES)
        .await
        .and_then(|bytes| go_json::first_object::<ConsentAnswer>(&bytes))
    else {
        return failure(StatusCode::BAD_REQUEST, "invalid JSON");
    };
    let request = AuthorizeRequest {
        client_id: answer.client_id,
        redirect_uri: answer.redirect_uri,
        code_challenge: answer.code_challenge,
        code_challenge_method: answer.code_challenge_method,
        response_type: answer.response_type,
    };
    if server.service.validate(&request).await.is_err() {
        return failure(StatusCode::BAD_REQUEST, "invalid authorization request");
    }
    let Some(mut target) = GoUrl::parse(&request.redirect_uri) else {
        return failure(StatusCode::BAD_REQUEST, "invalid redirect_uri");
    };
    let mut query = QueryValues::parse(&target.raw_query);
    if !answer.state.is_empty() {
        query.set("state", &answer.state);
    }
    if !answer.approve {
        query.set("error", "access_denied");
    } else {
        match server.service.approve(account_id, &request).await {
            Ok(code) => query.set("code", &code),
            Err(error) => {
                tracing::error!(%error, "approve oauth request");
                return failure(StatusCode::INTERNAL_SERVER_ERROR, "could not approve");
            }
        }
    }
    target.raw_query = query.encode();
    write_json(
        StatusCode::OK,
        &json!({ "redirect_url": target.without_userinfo_or_fragment() }),
    )
}

fn valid_media_type(value: &str) -> bool {
    let token = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|byte| byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&byte))
    };
    match value.split_once('/') {
        Some((kind, subtype)) => token(kind) && token(subtype),
        None => token(value),
    }
}

async fn post_form(headers: &HeaderMap, query: &str, body: Body) -> Option<QueryValues> {
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .map(|value| String::from_utf8_lossy(value.as_bytes()).into_owned())
        .unwrap_or_default();
    let mut form = QueryValues::default();
    if !content_type.is_empty() {
        let media_type = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        if !valid_media_type(&media_type) {
            return None;
        }
        if media_type == FORM_MEDIA_TYPE {
            let bytes = to_bytes(body, MAX_BODY_BYTES).await.ok()?;
            form = QueryValues::parse_strictly(&String::from_utf8_lossy(&bytes))?;
        }
    }
    QueryValues::parse_strictly(query)?;
    Some(form)
}

pub async fn token(
    State(server): State<Arc<OAuthServer>>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let Some(form) = post_form(&headers, &query.unwrap_or_default(), body).await else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "invalid form");
    };
    let issued = match form.get("grant_type").as_str() {
        "authorization_code" => {
            server
                .service
                .exchange_code(
                    &form.get("client_id"),
                    &form.get("code"),
                    &form.get("redirect_uri"),
                    &form.get("code_verifier"),
                )
                .await
        }
        "refresh_token" => {
            server
                .service
                .refresh(&form.get("client_id"), &form.get("refresh_token"))
                .await
        }
        _ => {
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "unsupported_grant_type",
                "use authorization_code or refresh_token",
            );
        }
    };
    match issued {
        Ok(tokens) => {
            let mut response = write_json(
                StatusCode::OK,
                &json!({
                    "access_token": tokens.access_token,
                    "token_type": "Bearer",
                    "expires_in": tokens.expires_in,
                    "refresh_token": tokens.refresh_token,
                    "scope": SCOPE,
                }),
            );
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            response
        }
        Err(Error::InvalidGrant) => oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "the code or token is invalid or expired",
        ),
        Err(error) => {
            tracing::error!(%error, "issue oauth token");
            oauth_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "could not issue token",
            )
        }
    }
}

#[derive(Serialize)]
struct ConnectionBody {
    client_id: String,
    name: String,
    #[serde(serialize_with = "web::rfc3339_option")]
    last_used_at: Option<DateTime<Utc>>,
    #[serde(serialize_with = "web::rfc3339")]
    expires_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct ConnectionList {
    connections: Vec<ConnectionBody>,
}

pub async fn connections(
    State(server): State<Arc<OAuthServer>>,
    MaybeUser(account_id): MaybeUser,
) -> Response {
    let Some(account_id) = account_id else {
        return failure(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    match server.service.connections(account_id).await {
        Ok(found) => write_json(
            StatusCode::OK,
            &ConnectionList {
                connections: found
                    .into_iter()
                    .map(|connection| ConnectionBody {
                        client_id: connection.client_id,
                        name: connection.name,
                        last_used_at: connection.last_used_at,
                        expires_at: connection.expires_at,
                    })
                    .collect(),
            },
        ),
        Err(error) => {
            tracing::error!(%error, "list oauth connections");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load connected apps",
            )
        }
    }
}

pub async fn disconnect(
    State(server): State<Arc<OAuthServer>>,
    MaybeUser(account_id): MaybeUser,
    Path(client_id): Path<String>,
) -> Response {
    let Some(account_id) = account_id else {
        return failure(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED);
    };
    match server.service.disconnect(account_id, &client_id).await {
        Ok(()) => web::no_content(),
        Err(error) => {
            tracing::error!(%error, "disconnect oauth client");
            failure(StatusCode::INTERNAL_SERVER_ERROR, "could not disconnect")
        }
    }
}

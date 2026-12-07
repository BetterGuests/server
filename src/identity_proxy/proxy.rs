use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use chrono::Utc;
use uuid::Uuid;

use super::{Config, Error};
use crate::identity::{MAX_UPLOAD_BYTES, sign};
use crate::web;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(28);
const MAX_RESPONSE_BYTES: usize = MAX_UPLOAD_BYTES + (1 << 20);

#[derive(Clone)]
pub struct Client {
    pub(super) config: Config,
    http: reqwest::Client,
}

pub(super) fn unavailable(error_kind: &str) -> Response {
    tracing::error!(error_kind, "ID check service unreachable");
    web::error(
        StatusCode::SERVICE_UNAVAILABLE,
        "the ID check isn't available right now; nothing was approved",
    )
}

pub(super) fn kind(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else {
        "request"
    }
}

impl Client {
    pub fn new(config: Config) -> Result<Self, Error> {
        let http = reqwest::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        Ok(Self { config, http })
    }

    pub fn base_url(&self) -> &str {
        &self.config.base_url
    }

    pub(super) fn signed(
        &self,
        account: Uuid,
        method: Method,
        request_uri: &str,
        body: Bytes,
    ) -> Result<reqwest::RequestBuilder, Error> {
        let mut headers = HeaderMap::new();
        sign(
            &mut headers,
            method.as_str(),
            request_uri,
            &self.config.secret,
            account,
            &body,
            Utc::now(),
        )?;
        if !body.is_empty() {
            headers.insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/octet-stream"),
            );
        }
        let target = format!("{}{request_uri}", self.config.base_url);
        Ok(self
            .http
            .request(method, target)
            .headers(headers)
            .body(body))
    }

    pub(super) async fn forward(
        &self,
        account: Uuid,
        method: Method,
        path: &str,
        query: &str,
        body: Bytes,
    ) -> Response {
        let request_uri = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        let Ok(request) = self.signed(account, method, &request_uri, body) else {
            return unavailable("sign");
        };
        let mut response = match request.send().await {
            Ok(response) => response,
            Err(error) => return unavailable(kind(&error)),
        };
        let status = response.status();
        let is_jpeg = response
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|value| value == "image/jpeg");
        let mut payload = Vec::new();
        while payload.len() < MAX_RESPONSE_BYTES {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    let room = MAX_RESPONSE_BYTES - payload.len();
                    payload.extend_from_slice(&chunk[..chunk.len().min(room)]);
                }
                Ok(None) => break,
                Err(error) => return unavailable(kind(&error)),
            }
        }
        let mut copied = Response::new(Body::from(payload));
        *copied.status_mut() = status;
        let headers = copied.headers_mut();
        let content_type = if is_jpeg {
            "image/jpeg"
        } else {
            "application/json"
        };
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
        headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        headers.insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if is_jpeg {
            headers.insert(
                header::CONTENT_DISPOSITION,
                HeaderValue::from_static("inline"),
            );
        }
        copied
    }
}

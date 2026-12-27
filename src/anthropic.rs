use std::time::Duration;

use chrono::{DateTime, Utc};
use rand::Rng;
use reqwest::StatusCode;
use reqwest::header::{self, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::web;

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2026-10-21";
const SERVER_SIDE_FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";
const WORKSPACE_HEADER: &str = "anthropic-workspace-id";
const FIRST_RETRY_SECONDS: f64 = 0.5;
const LONGEST_RETRY_SECONDS: f64 = 8.0;
pub(crate) const MODEL: &str = "claude-opus-5-5";

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("anthropic request: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("anthropic request: {status} {body}")]
    Status { status: StatusCode, body: String },
    #[error("anthropic response: {0}")]
    Response(String),
}

#[derive(Debug, Serialize)]
pub struct MessageRequest {
    max_tokens: u32,
    messages: Value,
    model: &'static str,
    fallbacks: &'static str,
    output_config: Value,
    system: Value,
}

impl MessageRequest {
    pub fn with_effort(mut self, effort: &str) -> Self {
        self.output_config["effort"] = effort.into();
        self
    }

    pub fn structured(max_tokens: u32, system: &str, content: Value, schema: Value) -> Self {
        Self {
            max_tokens,
            messages: json!([{ "content": content, "role": "user" }]),
            model: MODEL,
            fallbacks: "default",
            output_config: json!({
                "effort": "low",
                "format": { "schema": schema, "type": "json_schema" },
            }),
            system: json!([{ "text": system, "type": "text" }]),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct ContentBlock {
    #[serde(rename = "type", deserialize_with = "web::null_as_default")]
    kind: String,
    #[serde(deserialize_with = "web::null_as_default")]
    text: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Message {
    #[serde(deserialize_with = "web::null_as_default")]
    pub stop_reason: String,
    #[serde(deserialize_with = "web::null_as_default")]
    content: Vec<ContentBlock>,
}

impl Message {
    pub fn first_text(&self) -> Option<&str> {
        self.content
            .iter()
            .find(|block| block.kind == "text")
            .map(|block| block.text.as_str())
    }
}

#[derive(Clone)]
pub struct MessagesClient {
    http: reqwest::Client,
    url: String,
    headers: HeaderMap,
    max_retries: u32,
}

fn insert(headers: &mut HeaderMap, name: &str, value: &str) {
    if let (Ok(name), Ok(value)) = (
        HeaderName::from_bytes(name.as_bytes()),
        HeaderValue::from_str(value),
    ) {
        headers.insert(name, value);
    }
}

fn environment_headers() -> HeaderMap {
    let mut headers = HeaderMap::new();
    let custom = std::env::var("ANTHROPIC_CUSTOM_HEADERS").unwrap_or_default();
    for (name, value) in custom.split('\n').filter_map(|line| line.split_once(':')) {
        insert(&mut headers, name.trim(), value.trim());
    }
    headers
}

impl MessagesClient {
    pub fn new(api_key: &str, workspace_id: &str, max_retries: u32) -> Self {
        let base = std::env::var("ANTHROPIC_BASE_URL")
            .ok()
            .filter(|base| !base.is_empty())
            .unwrap_or_else(|| DEFAULT_BASE_URL.to_owned());
        Self::with_base_url(&base, api_key, workspace_id, max_retries)
    }

    pub fn with_base_url(
        base_url: &str,
        api_key: &str,
        workspace_id: &str,
        max_retries: u32,
    ) -> Self {
        let mut headers = environment_headers();
        insert(
            &mut headers,
            header::AUTHORIZATION.as_str(),
            &format!("Bearer {api_key}"),
        );
        insert(&mut headers, "anthropic-version", API_VERSION);
        insert(&mut headers, "anthropic-beta", SERVER_SIDE_FALLBACK_BETA);
        insert(&mut headers, header::ACCEPT.as_str(), "application/json");
        if !workspace_id.is_empty() {
            insert(&mut headers, WORKSPACE_HEADER, workspace_id);
        }
        Self {
            http: reqwest::Client::new(),
            url: format!("{}/v1/messages", base_url.trim_end_matches('/')),
            headers,
            max_retries,
        }
    }

    pub async fn create(&self, request: &MessageRequest) -> Result<Message, ApiError> {
        let mut attempt = 0;
        loop {
            let outcome = self.send(request).await;
            let failure = match outcome {
                Ok(message) => return Ok(message),
                Err(failure) => failure,
            };
            if attempt >= self.max_retries || !failure.retryable {
                return Err(failure.error);
            }
            tokio::time::sleep(failure.delay.unwrap_or_else(|| backoff(attempt))).await;
            attempt += 1;
        }
    }

    async fn send(&self, request: &MessageRequest) -> Result<Message, Failure> {
        let response = self
            .http
            .post(&self.url)
            .headers(self.headers.clone())
            .json(request)
            .send()
            .await
            .map_err(|error| Failure {
                error: error.into(),
                retryable: true,
                delay: None,
            })?;
        let status = response.status();
        let headers = response.headers().clone();
        let text = |name: &str| {
            headers
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
        };
        let asked = match text("x-should-retry") {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        };
        let delay = retry_after(text("retry-after-ms"), text("retry-after"));
        let body = response.bytes().await.map_err(|error| Failure {
            error: error.into(),
            retryable: asked != Some(false),
            delay,
        })?;
        if status.as_u16() >= 400 {
            let retryable = asked.unwrap_or_else(|| {
                matches!(status.as_u16(), 408 | 409 | 429) || status.is_server_error()
            });
            return Err(Failure {
                error: ApiError::Status {
                    status,
                    body: String::from_utf8_lossy(&body).into_owned(),
                },
                retryable,
                delay,
            });
        }
        let content_type = text(header::CONTENT_TYPE.as_str());
        let media_type = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let unusable = |reason: String| Failure {
            error: ApiError::Response(reason),
            retryable: false,
            delay: None,
        };
        if !media_type.contains("application/json") && !media_type.ends_with("+json") {
            return Err(unusable(format!("content type {content_type:?}")));
        }
        serde_json::from_slice(&body).map_err(|error| unusable(error.to_string()))
    }
}

struct Failure {
    error: ApiError,
    retryable: bool,
    delay: Option<Duration>,
}

fn seconds(value: f64) -> Duration {
    Duration::try_from_secs_f64(value.max(0.0)).unwrap_or(Duration::MAX)
}

fn retry_after(milliseconds: &str, after: &str) -> Option<Duration> {
    if let Ok(value) = milliseconds.parse::<f64>() {
        return Some(seconds(value / 1000.0));
    }
    if let Ok(value) = after.parse::<f64>() {
        return Some(seconds(value));
    }
    DateTime::parse_from_rfc2822(after).ok().map(|when| {
        (when.with_timezone(&Utc) - Utc::now())
            .to_std()
            .unwrap_or_default()
    })
}

fn backoff(attempt: u32) -> Duration {
    let delay =
        (FIRST_RETRY_SECONDS * f64::from(2_u32.saturating_pow(attempt))).min(LONGEST_RETRY_SECONDS);
    seconds(delay - rand::rng().random_range(0.0..delay / 4.0))
}

#[cfg(test)]
pub(crate) mod tests;

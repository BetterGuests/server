use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE;
use rand::Rng;
use reqwest::{Method, StatusCode, header};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub(super) const API_URL: &str = "https://api.stripe.com";
pub(super) const API_VERSION: &str = "2025-08-27.basil";
const USER_AGENT: &str = "BetterGuests-Server";
const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";
const HTTP_TIMEOUT: Duration = Duration::from_secs(80);
const DEFAULT_MAX_NETWORK_RETRIES: u32 = 2;
const MIN_RETRY_DELAY: Duration = Duration::from_millis(500);
const MAX_RETRY_DELAY: Duration = Duration::from_millis(5000);
const MAX_IDEMPOTENCY_KEY_BYTES: usize = 255;
const BODY_SAMPLE_BYTES: usize = 500;
const LOCK_TIMEOUT_CODE: &str = "lock_timeout";

fn is_zero(value: &u16) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StripeError {
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub charge: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub code: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub decline_code: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub doc_url: String,
    #[serde(skip_deserializing, skip_serializing_if = "is_zero")]
    pub status: u16,
    #[serde(deserialize_with = "crate::web::null_as_default")]
    pub message: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub developer_message: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub param: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub payment_method_type: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub request_id: String,
    #[serde(
        deserialize_with = "crate::web::null_as_default",
        skip_serializing_if = "String::is_empty"
    )]
    pub request_log_url: String,
    #[serde(rename = "type", deserialize_with = "crate::web::null_as_default")]
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StripeFailure {
    #[error("{}", serde_json::to_string(.0).unwrap_or_default())]
    Api(Box<StripeError>),
    #[error("{0}")]
    Unreadable(String),
    #[error("{0}")]
    Transport(String),
}

#[derive(Deserialize)]
struct ErrorEnvelope {
    #[serde(default)]
    error: Option<StripeError>,
}

#[derive(Default)]
pub(super) struct Form {
    pairs: Vec<(String, String)>,
}

impl Form {
    pub(super) fn add(&mut self, key: &str, value: impl Into<String>) -> &mut Self {
        self.pairs.push((key.to_owned(), value.into()));
        self
    }

    pub(super) fn set(&mut self, key: &str, value: impl Into<String>) {
        match self.pairs.iter_mut().find(|(existing, _)| existing == key) {
            Some(pair) => pair.1 = value.into(),
            None => {
                self.add(key, value);
            }
        }
    }

    pub(super) fn encode(&self) -> String {
        self.pairs
            .iter()
            .map(|(key, value)| {
                let key = query_escape(key).replace("%5B", "[").replace("%5D", "]");
                format!("{key}={}", query_escape(value))
            })
            .collect::<Vec<_>>()
            .join("&")
    }
}

pub(super) fn query_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                escaped.push(char::from(byte));
            }
            b' ' => escaped.push('+'),
            _ => escaped.push_str(&format!("%{byte:02X}")),
        }
    }
    escaped
}

fn new_idempotency_key() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let random: [u8; 4] = rand::rng().random();
    let mut suffix = URL_SAFE.encode(random);
    suffix.truncate(6);
    format!("{nanos}_{suffix}")
}

fn retry_delay(retries: u32) -> Duration {
    let delay = (MIN_RETRY_DELAY + MIN_RETRY_DELAY * retries * retries).min(MAX_RETRY_DELAY);
    let jitter = rand::rng().random_range(0..delay.as_nanos() as u64 / 4);
    (delay - Duration::from_nanos(jitter)).max(MIN_RETRY_DELAY)
}

fn unreadable(status: StatusCode, body: &[u8], cause: impl std::fmt::Display) -> StripeFailure {
    let mut sample =
        String::from_utf8_lossy(&body[..body.len().min(BODY_SAMPLE_BYTES)]).into_owned();
    if body.len() > BODY_SAMPLE_BYTES {
        sample.push_str(" ...");
    }
    let sample = sample.replace('\n', "\\n");
    StripeFailure::Unreadable(format!(
        "Couldn't deserialize JSON (response status: {}, body sample: '{sample}'): {cause}",
        status.as_u16()
    ))
}

fn parse_object<T: DeserializeOwned>(body: &[u8]) -> Result<T, serde_json::Error> {
    let object: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(body)?;
    serde_json::from_value(serde_json::Value::Object(object))
}

fn error_from(status: StatusCode, request_id: String, body: &[u8]) -> StripeFailure {
    match parse_object::<ErrorEnvelope>(body) {
        Err(cause) => unreadable(status, body, cause),
        Ok(envelope) => match envelope.error {
            None => StripeFailure::Unreadable(String::from_utf8_lossy(body).into_owned()),
            Some(mut error) => {
                error.status = status.as_u16();
                error.request_id = request_id;
                StripeFailure::Api(Box::new(error))
            }
        },
    }
}

struct Reply {
    status: StatusCode,
    asks_for_retry: bool,
    body: Vec<u8>,
}

struct Attempt {
    outcome: Result<Reply, StripeFailure>,
    retry: bool,
}

#[derive(Clone)]
pub(super) struct Client {
    http: reqwest::Client,
    base_url: String,
    secret_key: String,
    max_network_retries: u32,
}

impl Client {
    pub(super) fn new(secret_key: String) -> Self {
        Self {
            http: reqwest::Client::builder()
                .timeout(HTTP_TIMEOUT)
                .build()
                .expect("build the Stripe HTTP client"),
            base_url: API_URL.to_owned(),
            secret_key,
            max_network_retries: DEFAULT_MAX_NETWORK_RETRIES,
        }
    }

    pub(super) fn set_base_url(&mut self, url: &str) {
        let url = url.strip_suffix('/').unwrap_or(url);
        self.base_url = url.strip_suffix("/v1").unwrap_or(url).to_owned();
    }

    pub(super) fn set_max_network_retries(&mut self, retries: u32) {
        self.max_network_retries = retries;
    }

    pub(super) async fn get<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &Form,
    ) -> Result<T, StripeFailure> {
        let query = query.encode();
        let path = if query.is_empty() {
            path.to_owned()
        } else {
            format!("{path}?{query}")
        };
        self.call(Method::GET, &path, String::new(), None).await
    }

    pub(super) async fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        form: &Form,
        idempotency_key: Option<&str>,
    ) -> Result<T, StripeFailure> {
        let key = match idempotency_key {
            Some(key) => key.trim().to_owned(),
            None => new_idempotency_key(),
        };
        if key.len() > MAX_IDEMPOTENCY_KEY_BYTES {
            return Err(StripeFailure::Transport(
                "cannot use an idempotency key longer than 255 characters".to_owned(),
            ));
        }
        self.call(Method::POST, path, form.encode(), Some(key))
            .await
    }

    async fn call<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: String,
        idempotency_key: Option<String>,
    ) -> Result<T, StripeFailure> {
        let url = format!("{}{path}", self.base_url);
        let mut retries = 0;
        let reply = loop {
            let mut request = self
                .http
                .request(method.clone(), &url)
                .header(header::AUTHORIZATION, format!("Bearer {}", self.secret_key))
                .header(header::CONTENT_TYPE, FORM_CONTENT_TYPE)
                .header(header::USER_AGENT, USER_AGENT)
                .header("Stripe-Version", API_VERSION);
            if let Some(key) = &idempotency_key {
                request = request.header("Idempotency-Key", key);
            }
            if method == Method::POST {
                request = request.body(body.clone());
            }
            let attempt = Self::attempt(request).await;
            if !attempt.retry || retries >= self.max_network_retries {
                break attempt.outcome?;
            }
            tokio::time::sleep(retry_delay(retries)).await;
            retries += 1;
        };
        parse_object(&reply.body).map_err(|cause| unreadable(reply.status, &reply.body, cause))
    }

    async fn attempt(request: reqwest::RequestBuilder) -> Attempt {
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => return Self::transport_failure(error),
        };
        let status = response.status();
        let header_text = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        };
        let request_id = header_text("Request-Id");
        let asks_for_retry = header_text("Stripe-Should-Retry") == "true";
        let body = match response.bytes().await {
            Ok(body) => body.to_vec(),
            Err(error) => return Self::transport_failure(error),
        };
        if status.as_u16() < 400 {
            let reply = Reply {
                status,
                asks_for_retry,
                body,
            };
            return Attempt {
                retry: reply.asks_for_retry,
                outcome: Ok(reply),
            };
        }
        let failure = error_from(status, request_id, &body);
        let retry = match &failure {
            StripeFailure::Api(error) => {
                status == StatusCode::TOO_MANY_REQUESTS && error.code == LOCK_TIMEOUT_CODE
            }
            _ => true,
        };
        Attempt {
            outcome: Err(failure),
            retry,
        }
    }

    fn transport_failure(error: reqwest::Error) -> Attempt {
        let retry = !error.is_redirect() && !error.is_builder();
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        Attempt {
            outcome: Err(StripeFailure::Transport(message)),
            retry,
        }
    }
}

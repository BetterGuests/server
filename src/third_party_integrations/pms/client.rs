use std::io::Read;
use std::time::Duration;

use futures_util::stream::{self, StreamExt};
use reqwest::header::{
    ACCEPT, ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, HeaderValue, RETRY_AFTER,
};
use reqwest::redirect::Policy;
use reqwest::{Method, Request, RequestBuilder, Response, StatusCode};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use tokio::time::Instant;

use super::{Error, Grant, Property};

const API_REQUEST_DEADLINE: Duration = Duration::from_secs(15);
const MAX_API_RESPONSE_BYTES: usize = 16 << 20;
const MAX_COMPRESSED_BYTES: usize = MAX_API_RESPONSE_BYTES + (1 << 20);
const PARALLEL_DETAIL_LOOKUPS: usize = 5;
const LONGEST_RETRY_WAIT: Duration = Duration::from_secs(3);
const PREVIOUS_USER_AGENT: &str = "Go-http-client/1.1";

pub(in crate::third_party_integrations) fn new_api_client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(API_REQUEST_DEADLINE)
        .redirect(Policy::none())
        .user_agent(PREVIOUS_USER_AGENT)
        .build()
        .expect("property system HTTP client")
}

pub(in crate::third_party_integrations) trait Payload:
    DeserializeOwned + Default
{
    fn accepts(value: &Value) -> bool {
        value.is_object()
    }
}

impl<T: DeserializeOwned> Payload for Vec<T> {
    fn accepts(value: &Value) -> bool {
        value.is_array()
    }
}

fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(members) => Value::Object(
            members
                .into_iter()
                .filter(|(_, member)| !member.is_null())
                .map(|(name, member)| (name, without_nulls(member)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| {
                    if item.is_null() {
                        Value::Object(Map::new())
                    } else {
                        without_nulls(item)
                    }
                })
                .collect(),
        ),
        other => other,
    }
}

pub(super) fn decode_payload<T: Payload>(bytes: &[u8]) -> Option<T> {
    let text = String::from_utf8_lossy(bytes);
    let first = serde_json::Deserializer::from_str(&text)
        .into_iter::<Value>()
        .next()?
        .ok()?;
    if first.is_null() {
        return Some(T::default());
    }
    if !T::accepts(&first) {
        return None;
    }
    serde_json::from_value(without_nulls(first)).ok()
}

pub(super) fn failed(detail: impl std::fmt::Display) -> Error {
    Error::ProviderFailed(format!(": {detail}"))
}

pub(super) fn transport_failed(error: reqwest::Error) -> Error {
    let mut detail = error.to_string();
    let mut cause = std::error::Error::source(&error);
    while let Some(inner) = cause {
        detail = format!("{detail}: {inner}");
        cause = inner.source();
    }
    failed(detail)
}

fn deadline_exceeded() -> Error {
    failed("context deadline exceeded")
}

pub(super) async fn within<T>(
    deadline: Instant,
    work: impl Future<Output = Result<T, Error>>,
) -> Result<T, Error> {
    if Instant::now() >= deadline {
        return Err(deadline_exceeded());
    }
    tokio::time::timeout_at(deadline, work)
        .await
        .unwrap_or_else(|_| Err(deadline_exceeded()))
}

pub(super) fn asking_for_json(request: RequestBuilder) -> Result<Request, Error> {
    let mut request = request.build().map_err(transport_failed)?;
    request
        .headers_mut()
        .insert(ACCEPT, HeaderValue::from_static("application/json"));
    request
        .headers_mut()
        .insert(ACCEPT_ENCODING, HeaderValue::from_static("gzip"));
    Ok(request)
}

pub(super) async fn fetch_json<T: Payload>(
    client: &reqwest::Client,
    request: RequestBuilder,
    deadline: Instant,
) -> Result<T, Error> {
    let request = asking_for_json(request)?;
    within(deadline, async {
        let is_post = request.method() == Method::POST;
        let response = send_waiting_out_short_limits(client, request).await?;
        match response.status() {
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Error::CredentialsRefused),
            StatusCode::BAD_REQUEST if is_post => Err(Error::CredentialsRefused),
            StatusCode::TOO_MANY_REQUESTS => Err(Error::ProviderBusy),
            StatusCode::OK => {
                let body = read_limited(response).await?;
                decode_payload(&body).ok_or_else(|| failed("decode: unexpected response"))
            }
            status => Err(failed(format!("status {}", status.as_u16()))),
        }
    })
    .await
}

pub(super) async fn send_waiting_out_short_limits(
    client: &reqwest::Client,
    request: Request,
) -> Result<Response, Error> {
    let again = (request.method() == Method::GET)
        .then(|| request.try_clone())
        .flatten();
    let response = client.execute(request).await.map_err(transport_failed)?;
    let Some(again) = again.filter(|_| response.status() == StatusCode::TOO_MANY_REQUESTS) else {
        return Ok(response);
    };
    match retry_after(&response) {
        Some(wait) if wait <= LONGEST_RETRY_WAIT => {
            drop(response);
            tokio::time::sleep(wait).await;
            client.execute(again).await.map_err(transport_failed)
        }
        _ => Ok(response),
    }
}

fn retry_after(response: &Response) -> Option<Duration> {
    let seconds: i64 = response
        .headers()
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .parse()
        .ok()?;
    u64::try_from(seconds).ok().map(Duration::from_secs)
}

pub(super) async fn read_limited(mut response: Response) -> Result<Vec<u8>, Error> {
    let compressed = response
        .headers()
        .get(CONTENT_ENCODING)
        .is_some_and(|encoding| encoding.as_bytes().eq_ignore_ascii_case(b"gzip"));
    let limit = if compressed {
        MAX_COMPRESSED_BYTES
    } else {
        MAX_API_RESPONSE_BYTES
    };
    let mut body = Vec::new();
    while body.len() < limit {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                body.extend_from_slice(&chunk[..chunk.len().min(limit - body.len())]);
            }
            Ok(None) | Err(_) => break,
        }
    }
    Ok(if compressed { inflate(&body) } else { body })
}

fn inflate(compressed: &[u8]) -> Vec<u8> {
    let mut body = Vec::new();
    let _ = flate2::read::MultiGzDecoder::new(compressed)
        .take(MAX_API_RESPONSE_BYTES as u64)
        .read_to_end(&mut body);
    body
}

pub(super) async fn get_json<T: Payload>(
    client: &reqwest::Client,
    address: &str,
    headers: &[(&str, &str)],
    deadline: Instant,
) -> Result<T, Error> {
    let mut request = client.get(address);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    fetch_json(client, request, deadline).await
}

pub(super) async fn post_json<T: Payload>(
    client: &reqwest::Client,
    address: &str,
    headers: &[(&str, &str)],
    body: &impl Serialize,
    deadline: Instant,
    refusal: impl FnOnce(StatusCode, &[u8]) -> Error,
) -> Result<T, Error> {
    let mut request = with_json(client.post(address), body)?;
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    send_json(client, request, deadline, refusal).await
}

pub(in crate::third_party_integrations) fn with_json(
    request: RequestBuilder,
    body: &impl Serialize,
) -> Result<RequestBuilder, Error> {
    let body = serde_json::to_vec(body).map_err(failed)?;
    Ok(request.header(CONTENT_TYPE, "application/json").body(body))
}

pub(in crate::third_party_integrations) async fn send_json<T: Payload>(
    client: &reqwest::Client,
    request: RequestBuilder,
    deadline: Instant,
    refusal: impl FnOnce(StatusCode, &[u8]) -> Error,
) -> Result<T, Error> {
    let request = asking_for_json(request)?;
    within(deadline, async {
        let response = client.execute(request).await.map_err(transport_failed)?;
        let status = response.status();
        let body = read_limited(response).await?;
        if !status.is_success() {
            return Err(refusal(status, &body));
        }
        decode_payload(&body).ok_or_else(|| failed("decode: unexpected response"))
    })
    .await
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct TokenResponse {
    pub(super) access_token: String,
    pub(super) refresh_token: String,
    pub(super) expires_in: i64,
}

impl Payload for TokenResponse {}

impl TokenResponse {
    pub(super) fn grant(self) -> Grant {
        Grant {
            access_token: self.access_token,
            refresh_token: self.refresh_token,
            expires_in: self.expires_in,
        }
    }
}

pub(super) async fn fetch_token(
    client: &reqwest::Client,
    request: RequestBuilder,
    deadline: Instant,
) -> Result<TokenResponse, Error> {
    let token: TokenResponse = fetch_json(client, request, deadline).await?;
    if token.access_token.is_empty() {
        return Err(failed("no access token"));
    }
    Ok(token)
}

async fn numbered<T>(index: usize, work: impl Future<Output = T>) -> (usize, T) {
    (index, work.await)
}

pub(super) async fn complete_each<F, Fut>(
    properties: Vec<Property>,
    complete: F,
) -> (Vec<Property>, Result<(), Error>)
where
    F: Fn(Property) -> Fut,
    Fut: Future<Output = (Property, Result<(), Error>)>,
{
    let pending: Vec<_> = properties
        .into_iter()
        .map(complete)
        .enumerate()
        .map(|(index, work)| numbered(index, work))
        .collect();
    let mut finished = stream::iter(pending).buffer_unordered(PARALLEL_DETAIL_LOOKUPS);
    let mut completed = Vec::new();
    let mut first_failure = Ok(());
    while let Some((index, (property, result))) = finished.next().await {
        completed.push((index, property));
        first_failure = first_failure.and(result);
    }
    completed.sort_by_key(|(index, _)| *index);
    let properties = completed.into_iter().map(|(_, property)| property);
    (properties.collect(), first_failure)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, PartialOrd)]
pub(in crate::third_party_integrations) struct FlexibleNumber(
    pub(in crate::third_party_integrations) f64,
);

impl<'de> Deserialize<'de> for FlexibleNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let number = match Value::deserialize(deserializer)? {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.parse::<f64>().ok().filter(|number| {
                !number.is_infinite() || text.to_ascii_lowercase().contains("inf")
            }),
            _ => None,
        };
        Ok(Self(number.unwrap_or_default()))
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
pub(in crate::third_party_integrations) struct FlexibleId(
    pub(in crate::third_party_integrations) String,
);

impl<'de> Deserialize<'de> for FlexibleId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = match Value::deserialize(deserializer)? {
            Value::String(text) => text.trim_matches('"').to_owned(),
            other => other.to_string(),
        };
        Ok(Self(if text == "null" { String::new() } else { text }))
    }
}

pub(super) fn go_order(first: f64, second: f64) -> std::cmp::Ordering {
    match (first.is_nan(), second.is_nan()) {
        (true, true) => std::cmp::Ordering::Equal,
        (true, false) => std::cmp::Ordering::Less,
        (false, true) => std::cmp::Ordering::Greater,
        (false, false) => first
            .partial_cmp(&second)
            .unwrap_or(std::cmp::Ordering::Equal),
    }
}

pub(super) fn cents(amount: FlexibleNumber) -> i64 {
    const LARGEST: f64 = 10_000_000.0;
    let amount = amount.0;
    if amount <= 0.0 || amount > LARGEST / 100.0 {
        return 0;
    }
    (amount * 100.0 + 0.5) as i64
}

pub(super) fn sensible_nightly_cents(amount: FlexibleNumber) -> i64 {
    const LARGEST: f64 = 10_000_000.0;
    let amount = amount.0;
    if amount.is_nan() || amount <= 0.0 || amount > LARGEST {
        return 0;
    }
    amount.round() as i64
}

pub(super) fn detail_address(base: &str, prefix: &str, id: &str, suffix: &str) -> Option<String> {
    if id == "." || id == ".." {
        return None;
    }
    let id = super::text::path_escape(id);
    Some(format!("{base}{prefix}{id}{suffix}"))
}

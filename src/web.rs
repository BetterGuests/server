use axum::body::Body;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::value::RawValue;
use uuid::Uuid;

pub const AUTHENTICATION_REQUIRED: &str = "authentication required";

pub fn encode<T: Serialize + ?Sized>(body: &T) -> Vec<u8> {
    let mut encoded = serde_json::to_vec(body).unwrap_or_default();
    encoded.push(b'\n');
    encoded
}

pub fn json<T: Serialize + ?Sized>(status: StatusCode, body: &T) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        encode(body),
    )
        .into_response()
}

pub fn error(status: StatusCode, message: &str) -> Response {
    json(status, &serde_json::json!({ "error": message }))
}

pub fn error_with_code(status: StatusCode, message: &str, code: &str) -> Response {
    if code.is_empty() {
        return error(status, message);
    }
    json(
        status,
        &serde_json::json!({ "code": code, "error": message }),
    )
}

pub fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

pub async fn read_body(body: Body, limit: usize) -> Option<Bytes> {
    axum::body::to_bytes(body, limit).await.ok()
}

fn json_object<T: DeserializeOwned + Default>(raw: &RawValue) -> Option<T> {
    let text = raw.get();
    if text == "null" {
        return Some(T::default());
    }
    if !text.starts_with('{') {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    serde_json::from_value(value).ok()
}

pub fn decode_first<T: DeserializeOwned + Default>(bytes: &[u8]) -> Option<(T, &[u8])> {
    let mut values = serde_json::Deserializer::from_slice(bytes).into_iter::<&RawValue>();
    let object = json_object(values.next()?.ok()?)?;
    let mut rest = &bytes[values.byte_offset()..];
    while let [b' ' | b'\t' | b'\r' | b'\n', tail @ ..] = rest {
        rest = tail;
    }
    Some((object, rest))
}

pub fn decode<T: DeserializeOwned + Default>(bytes: &[u8]) -> Option<T> {
    decode_first(bytes)
        .filter(|(_, rest)| rest.is_empty())
        .map(|(object, _)| object)
}

pub fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

pub fn format_time(value: &DateTime<Utc>) -> String {
    let full = value.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let Some((whole, fraction)) = full.trim_end_matches('Z').split_once('.') else {
        return full;
    };
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        format!("{whole}Z")
    } else {
        format!("{whole}.{fraction}Z")
    }
}

pub fn rfc3339<S: Serializer>(value: &DateTime<Utc>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format_time(value))
}

pub fn rfc3339_option<S: Serializer>(
    value: &Option<DateTime<Utc>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match value {
        Some(value) => rfc3339(value, serializer),
        None => serializer.serialize_none(),
    }
}

#[derive(Clone, Copy)]
pub struct FromAgentTool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CurrentUser(pub Uuid);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MaybeUser(pub Option<Uuid>);

pub fn signed_in_user(parts: &Parts) -> Option<Uuid> {
    parts
        .extensions
        .get::<CurrentUser>()
        .map(|user| user.0)
        .filter(|id| !id.is_nil())
}

impl<S: Send + Sync> FromRequestParts<S> for CurrentUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        signed_in_user(parts)
            .map(CurrentUser)
            .ok_or_else(|| error(StatusCode::UNAUTHORIZED, AUTHENTICATION_REQUIRED))
    }
}

impl<S: Send + Sync> FromRequestParts<S> for MaybeUser {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        Ok(MaybeUser(signed_in_user(parts)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_is_one_object_or_null() {
        type Body = std::collections::HashMap<String, i32>;
        assert_eq!(decode::<Body>(b"null"), Some(Body::new()));
        assert_eq!(
            decode::<Body>(b" {\"a\":1} \n").map(|body| body["a"]),
            Some(1)
        );
        assert_eq!(decode::<Body>(b"[1]"), None);
        assert_eq!(decode::<Body>(b"{} {}"), None);
        assert!(decode_first::<Body>(b"{} {}").is_some_and(|(_, rest)| rest == b"{}"));
    }

    #[test]
    fn times_trim_trailing_zeros_like_the_previous_server() {
        let whole = DateTime::from_timestamp(0, 0).unwrap();
        assert_eq!(format_time(&whole), "1970-01-01T00:00:00Z");
        let fraction = DateTime::from_timestamp(0, 120_000_000).unwrap();
        assert_eq!(format_time(&fraction), "1970-01-01T00:00:00.12Z");
    }
}

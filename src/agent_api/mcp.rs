use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use rand::TryRngCore;
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tower::ServiceExt;

use super::tools::{TOOLS, needs_sign_in};
use crate::agent_oauth::go_json;
use crate::agent_oauth::go_url::QueryValues;
use crate::bookings::APP_UPDATE_NEEDED_CODE;
use crate::web;
use crate::web::FromAgentTool;

const CONFIRMATION_TTL: Duration = Duration::from_secs(15 * 60);
const PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_BODY_BYTES: usize = 1 << 20;
const NOT_SIGNED_IN: &str = "The guest is not signed in to BetterGuests.";
const FORWARDED_HEADERS: [&str; 3] = ["x-real-ip", "x-forwarded-for", "user-agent"];

type Clock = Box<dyn Fn() -> DateTime<Utc> + Send + Sync>;

pub struct McpServer {
    upstream: RwLock<Option<Router>>,
    metadata_url: String,
    secret: Vec<u8>,
    stays_url: String,
    now: Clock,
}

#[derive(Serialize)]
struct RpcError {
    code: i32,
    message: &'static str,
}

#[derive(Serialize)]
struct RpcResponse<'a> {
    jsonrpc: &'static str,
    id: &'a RawValue,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<RpcError>,
}

struct RpcRequest {
    id: Option<Box<RawValue>>,
    method: String,
    params: Option<Box<RawValue>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ToolCall {
    #[serde(deserialize_with = "web::null_as_default")]
    name: String,
    arguments: Option<Value>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Arguments {
    #[serde(deserialize_with = "web::null_as_default")]
    query: String,
    #[serde(deserialize_with = "web::null_as_default")]
    listing_id: String,
    #[serde(deserialize_with = "web::null_as_default")]
    booking_id: String,
    #[serde(deserialize_with = "web::null_as_default")]
    check_in: String,
    #[serde(deserialize_with = "web::null_as_default")]
    check_out: String,
    #[serde(deserialize_with = "web::null_as_default")]
    guests: i64,
    expected_total_cents: Option<i64>,
    #[serde(deserialize_with = "web::null_as_default")]
    guest_confirmed: bool,
    #[serde(deserialize_with = "web::null_as_default")]
    confirmation_token: String,
}

struct UpstreamCall {
    method: Method,
    path: String,
    query: QueryValues,
    body: Option<Value>,
}

struct Caller {
    authorization: Option<HeaderValue>,
    headers: Vec<(&'static str, HeaderValue)>,
    address: Option<ConnectInfo<SocketAddr>>,
}

impl Caller {
    fn of(request: &Request) -> Self {
        let present = |name: &str| {
            request
                .headers()
                .get(name)
                .filter(|value| !value.is_empty())
                .cloned()
        };
        Self {
            authorization: present(header::AUTHORIZATION.as_str()),
            headers: FORWARDED_HEADERS
                .into_iter()
                .filter_map(|name| present(name).map(|value| (name, value)))
                .collect(),
            address: request.extensions().get().copied(),
        }
    }
}

struct Outcome {
    result: Value,
    unauthorized: bool,
}

fn tool_text(text: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
}

fn answered(text: &str, is_error: bool) -> Outcome {
    Outcome {
        result: tool_text(text, is_error),
        unauthorized: false,
    }
}

fn sign_in_required() -> Outcome {
    Outcome {
        result: tool_text(NOT_SIGNED_IN, true),
        unauthorized: true,
    }
}

fn parse_request(bytes: &[u8]) -> Option<RpcRequest> {
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let fields = Option::<HashMap<String, Box<RawValue>>>::deserialize(&mut deserializer).ok()?;
    let mut request = RpcRequest {
        id: None,
        method: String::new(),
        params: None,
    };
    for (name, value) in fields.unwrap_or_default() {
        match name.to_lowercase().as_str() {
            "jsonrpc" => {
                serde_json::from_str::<Option<String>>(value.get()).ok()?;
            }
            "id" => request.id = Some(value),
            "method" => {
                request.method = serde_json::from_str::<Option<String>>(value.get())
                    .ok()?
                    .unwrap_or_default();
            }
            "params" => request.params = Some(value),
            _ => {}
        }
    }
    Some(request)
}

fn write(status: StatusCode, content_type: &'static str, body: &RpcResponse<'_>) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, content_type)],
        web::encode(body),
    )
        .into_response()
}

fn method_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [
            (header::ALLOW, "POST"),
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        "method not allowed\n",
    )
        .into_response()
}

pub async fn mcp(State(server): State<Arc<McpServer>>, request: Request) -> Response {
    if request.method() != Method::POST {
        return method_not_allowed();
    }
    let caller = Caller::of(&request);
    let parsed = web::read_body(request.into_body(), MAX_BODY_BYTES)
        .await
        .and_then(|bytes| parse_request(&bytes));
    let Some(rpc) = parsed else {
        return write(
            StatusCode::OK,
            "application/json",
            &RpcResponse {
                jsonrpc: "2.0",
                id: RawValue::NULL,
                result: None,
                error: Some(RpcError {
                    code: -32700,
                    message: "parse error",
                }),
            },
        );
    };
    let Some(id) = rpc.id else {
        return StatusCode::ACCEPTED.into_response();
    };
    let mut response = RpcResponse {
        jsonrpc: "2.0",
        id: &id,
        result: None,
        error: None,
    };
    let mut unauthorized = false;
    match rpc.method.as_str() {
        "initialize" => {
            response.result = Some(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "betterguests", "version": "1.0.0" },
                "instructions": "Find and book stays. Always call get_quote and show the guest the exact total before book_stay, and only book after the guest explicitly agrees. Bookings may need host approval.",
            }));
        }
        "ping" => response.result = Some(json!({})),
        "tools/list" => response.result = Some(json!({ "tools": *TOOLS })),
        "tools/call" => {
            let outcome = server.call(&caller, rpc.params.as_deref()).await;
            unauthorized = outcome.unauthorized;
            response.result = Some(outcome.result);
        }
        _ => {
            response.error = Some(RpcError {
                code: -32601,
                message: "method not found",
            });
        }
    }
    if !unauthorized {
        return write(StatusCode::OK, "application/json", &response);
    }
    let mut refused = write(
        StatusCode::UNAUTHORIZED,
        "text/plain; charset=utf-8",
        &response,
    );
    if let Ok(challenge) = HeaderValue::from_str(&server.challenge()) {
        refused
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, challenge);
    }
    refused
}

impl McpServer {
    pub fn new(metadata_url: impl Into<String>, secret: Vec<u8>, web_url: &str) -> Self {
        Self::with_clock(metadata_url, secret, web_url, Utc::now)
    }

    pub fn with_clock(
        metadata_url: impl Into<String>,
        mut secret: Vec<u8>,
        web_url: &str,
        now: impl Fn() -> DateTime<Utc> + Send + Sync + 'static,
    ) -> Self {
        if secret.is_empty() {
            secret = vec![0; 32];
            OsRng
                .try_fill_bytes(&mut secret)
                .expect("the operating system provides randomness");
            tracing::warn!(
                "AGENT_CONFIRM_SECRET is not set: agent booking confirmations only work on one instance"
            );
        }
        Self {
            upstream: RwLock::new(None),
            metadata_url: metadata_url.into(),
            secret,
            stays_url: format!("{}/stays", web_url.trim_end_matches('/')),
            now: Box::new(now),
        }
    }

    pub fn set_upstream(&self, upstream: Router) {
        *self
            .upstream
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(upstream);
    }

    fn upstream(&self) -> Option<Router> {
        self.upstream
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn challenge(&self) -> String {
        let quoted = self.metadata_url.replace('\\', "\\\\").replace('"', "\\\"");
        format!("Bearer resource_metadata=\"{quoted}\", scope=\"stays\"")
    }

    async fn call(&self, caller: &Caller, params: Option<&RawValue>) -> Outcome {
        let Some(call) = params.and_then(|raw| go_json::object::<ToolCall>(raw.get().as_bytes()))
        else {
            return answered("invalid tool call", true);
        };
        let arguments = match &call.arguments {
            None => Some(Arguments::default()),
            Some(value) => go_json::object::<Arguments>(value.to_string().as_bytes()),
        };
        let Some(arguments) = arguments else {
            return answered("invalid arguments", true);
        };
        let authorization = caller.authorization.as_ref();
        if needs_sign_in(&call.name) && authorization.is_none() {
            return sign_in_required();
        }
        if call.name == "book_stay" {
            let bearer = authorization.map(HeaderValue::as_bytes).unwrap_or_default();
            if let Err(refusal) = self.check_booking(bearer, &arguments) {
                return answered(refusal, true);
            }
        }
        let upstream_call = match route(&call.name, &arguments) {
            Ok(upstream_call) => upstream_call,
            Err(refusal) => return answered(refusal, true),
        };
        let Some(upstream) = self.upstream() else {
            return answered("service unavailable", true);
        };
        let Some(request) = inner_request(upstream_call, caller) else {
            return answered("service unavailable", true);
        };
        let Ok(response) = upstream.oneshot(request).await;
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap_or_default();
        let mut text = String::from_utf8_lossy(&body).into_owned();
        if status == StatusCode::UNAUTHORIZED {
            return sign_in_required();
        }
        if call.name == "book_stay"
            && status == StatusCode::CONFLICT
            && refused_with(&text, APP_UPDATE_NEEDED_CODE)
        {
            return answered(&self.book_on_the_website(&arguments.listing_id), true);
        }
        if status.as_u16() >= 400 {
            return answered(&text, true);
        }
        if call.name == "get_quote"
            && let Some(bearer) = authorization
        {
            text = self.with_confirmation(text, bearer.as_bytes(), &arguments);
        }
        answered(&text, false)
    }

    fn book_on_the_website(&self, listing_id: &str) -> String {
        format!(
            "Not booked. This place takes payment on the website. Ask the guest to book it there: {}/{listing_id}",
            self.stays_url
        )
    }

    fn confirmation_mac(
        &self,
        authorization: &[u8],
        arguments: &Arguments,
        total: i64,
        expires: i64,
    ) -> String {
        let mut mac =
            Hmac::<Sha256>::new_from_slice(&self.secret).expect("HMAC accepts a key of any length");
        let message = format!(
            "{}|{}|{}|{}|{total}|{expires}",
            hex::encode(Sha256::digest(authorization)),
            arguments.listing_id.to_lowercase(),
            arguments.check_in,
            arguments.check_out,
        );
        mac.update(message.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }

    fn with_confirmation(
        &self,
        quote_json: String,
        authorization: &[u8],
        arguments: &Arguments,
    ) -> String {
        let Ok(Value::Object(mut quote)) = serde_json::from_str::<Value>(&quote_json) else {
            return quote_json;
        };
        let Some(total) = quote.get("total_cents").and_then(Value::as_f64) else {
            return quote_json;
        };
        let expires = ((self.now)() + CONFIRMATION_TTL).timestamp();
        let mac = self.confirmation_mac(authorization, arguments, total as i64, expires);
        quote.insert(
            "confirmation_token".into(),
            format!("{expires}.{mac}").into(),
        );
        quote.insert(
            "confirmation_valid_minutes".into(),
            (CONFIRMATION_TTL.as_secs() / 60).into(),
        );
        let mut quote = Value::Object(quote);
        write_whole_numbers_without_fractions(&mut quote);
        quote.to_string()
    }

    fn check_booking(
        &self,
        authorization: &[u8],
        arguments: &Arguments,
    ) -> Result<(), &'static str> {
        if !arguments.guest_confirmed {
            return Err(
                "Not booked. Show the guest the quote total and ask them to confirm, then call again with guest_confirmed=true.",
            );
        }
        let total = match arguments.expected_total_cents {
            Some(total) if !arguments.confirmation_token.is_empty() => total,
            _ => {
                return Err(
                    "Not booked. Call get_quote first, then pass its total_cents as expected_total_cents and its confirmation_token.",
                );
            }
        };
        let token = &arguments.confirmation_token;
        let (expiry, mac) = token.split_once('.').unwrap_or((token, ""));
        let expires = match expiry.parse::<i64>() {
            Ok(expires) if (self.now)().timestamp() <= expires => expires,
            _ => {
                return Err(
                    "Not booked. The quote expired. Call get_quote again and show the guest the new total.",
                );
            }
        };
        let wanted = self.confirmation_mac(authorization, arguments, total, expires);
        if !bool::from(mac.as_bytes().ct_eq(wanted.as_bytes())) {
            return Err(
                "Not booked. The confirmation does not match this listing, these dates or this price. Call get_quote again.",
            );
        }
        Ok(())
    }
}

fn write_whole_numbers_without_fractions(value: &mut Value) {
    match value {
        Value::Number(number) if number.is_f64() => {
            if let Some(float) = number.as_f64()
                && float.fract() == 0.0
                && float.abs() < 9e15
            {
                *value = Value::from(float as i64);
            }
        }
        Value::Array(items) => items
            .iter_mut()
            .for_each(write_whole_numbers_without_fractions),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(write_whole_numbers_without_fractions),
        _ => {}
    }
}

fn refused_with(body: &str, code: &str) -> bool {
    serde_json::from_str::<Value>(body).is_ok_and(|body| body["code"] == code)
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id
            .bytes()
            .all(|byte| byte == b'-' || byte.is_ascii_hexdigit())
}

fn get(path: String, query: QueryValues) -> UpstreamCall {
    UpstreamCall {
        method: Method::GET,
        path,
        query,
        body: None,
    }
}

fn route(name: &str, arguments: &Arguments) -> Result<UpstreamCall, &'static str> {
    let mut query = QueryValues::default();
    let dated = !arguments.check_in.is_empty() && !arguments.check_out.is_empty();
    match name {
        "search_stays" => {
            query.set("q", &arguments.query);
            for (key, value) in [
                ("check_in", &arguments.check_in),
                ("check_out", &arguments.check_out),
            ] {
                if !value.is_empty() {
                    query.set(key, value);
                }
            }
            if arguments.guests > 0 {
                query.set("guests", &arguments.guests.to_string());
            }
            Ok(get("/api/v1/listings/search".into(), query))
        }
        "get_listing" => {
            if !valid_id(&arguments.listing_id) {
                return Err("listing_id is required");
            }
            Ok(get(
                format!("/api/v1/listings/{}", arguments.listing_id),
                query,
            ))
        }
        "get_quote" => {
            if !valid_id(&arguments.listing_id) || !dated {
                return Err("listing_id, check_in and check_out are required");
            }
            query.set("starts_on", &arguments.check_in);
            query.set("ends_on", &arguments.check_out);
            Ok(get(
                format!("/api/v1/listings/{}/quote", arguments.listing_id),
                query,
            ))
        }
        "book_stay" => {
            let total = arguments
                .expected_total_cents
                .filter(|_| valid_id(&arguments.listing_id) && dated)
                .ok_or(
                    "listing_id, check_in, check_out and expected_total_cents (from get_quote total_cents) are required",
                )?;
            Ok(UpstreamCall {
                method: Method::POST,
                path: "/api/v1/bookings".into(),
                query,
                body: Some(json!({
                    "listing_id": arguments.listing_id,
                    "starts_on": arguments.check_in,
                    "ends_on": arguments.check_out,
                    "expected_total_cents": total,
                })),
            })
        }
        "get_booking" => {
            if !valid_id(&arguments.booking_id) {
                return Err("booking_id is required");
            }
            Ok(get(
                format!("/api/v1/bookings/{}", arguments.booking_id),
                query,
            ))
        }
        "list_my_bookings" => Ok(get("/api/v1/bookings".into(), query)),
        _ => Err("unknown tool"),
    }
}

fn inner_request(call: UpstreamCall, caller: &Caller) -> Option<Request> {
    let mut target = call.path;
    let query = call.query.encode();
    if !query.is_empty() {
        target.push('?');
        target.push_str(&query);
    }
    let mut builder = axum::http::Request::builder()
        .method(call.method)
        .uri(target);
    for (name, value) in &caller.headers {
        builder = builder.header(*name, value);
    }
    if let Some(authorization) = &caller.authorization {
        builder = builder.header(header::AUTHORIZATION, authorization);
    }
    let body = match call.body {
        Some(body) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(body.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).ok()?;
    request.extensions_mut().insert(FromAgentTool);
    if let Some(address) = &caller.address {
        request.extensions_mut().insert(*address);
    }
    Some(request)
}

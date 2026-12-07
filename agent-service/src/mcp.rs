use std::{
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api::Api,
    config::Config,
    confirmation::{Confirmations, Quote, Refusal, VALID_SECONDS},
    tools::{self, Arguments},
};

const PROTOCOL_VERSION: &str = "2025-06-18";
const MAX_BODY_BYTES: usize = 1 << 20;
const NOT_SIGNED_IN: &str = "The guest is not signed in to BetterGuests.";
const INSTRUCTIONS: &str = "Find and book stays. Always call get_quote and show the guest the exact total before book_stay, and only book after the guest explicitly agrees. Bookings may need host approval.";

struct Server {
    api: Api,
    confirmations: Confirmations,
    metadata_url: String,
}

#[derive(Deserialize)]
struct Request {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    method: String,
    #[serde(default)]
    params: Value,
}

#[derive(Deserialize)]
struct Call {
    #[serde(default)]
    name: String,
    #[serde(default)]
    arguments: Value,
}

enum Outcome {
    Done(Value),
    SignInNeeded,
}

pub fn router(config: Config) -> Result<Router, reqwest::Error> {
    let server = Arc::new(Server {
        api: Api::new(config.api_url, config.service_secret)?,
        confirmations: Confirmations::new(&config.confirm_secret),
        metadata_url: config.metadata_url,
    });
    Ok(Router::new()
        .route("/health", get(|| async { "OK" }))
        .route("/mcp", post(handle))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(server))
}

async fn handle(State(server): State<Arc<Server>>, headers: HeaderMap, body: Bytes) -> Response {
    let Ok(request) = serde_json::from_slice::<Request>(&body) else {
        return Json(failure(Value::Null, -32700, "parse error")).into_response();
    };
    let Some(id) = request.id else {
        return StatusCode::ACCEPTED.into_response();
    };
    let result = match request.method.as_str() {
        "initialize" => json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": { "tools": {} },
            "serverInfo": { "name": "betterguests", "version": "1.0.0" },
            "instructions": INSTRUCTIONS,
        }),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools::definitions() }),
        "tools/call" => match server.call(&headers, request.params).await {
            Outcome::Done(result) => result,
            Outcome::SignInNeeded => return server.challenge(id),
        },
        _ => return Json(failure(id, -32601, "method not found")).into_response(),
    };
    Json(success(id, result)).into_response()
}

fn success(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn failure(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

fn text(content: &str, is_error: bool) -> Value {
    json!({ "content": [{ "type": "text", "text": content }], "isError": is_error })
}

fn refused(message: &str) -> Outcome {
    Outcome::Done(text(message, true))
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(i64::MAX, |elapsed| elapsed.as_secs() as i64)
}

impl Server {
    fn challenge(&self, id: Value) -> Response {
        let challenge = format!(
            r#"Bearer resource_metadata="{}", scope="stays""#,
            self.metadata_url
        );
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, challenge)],
            Json(success(id, text(NOT_SIGNED_IN, true))),
        )
            .into_response()
    }

    async fn call(&self, headers: &HeaderMap, params: Value) -> Outcome {
        let Ok(call) = serde_json::from_value::<Call>(params) else {
            return refused("invalid tool call");
        };
        let arguments = match call.arguments {
            Value::Null => Arguments::default(),
            value => match serde_json::from_value(value) {
                Ok(arguments) => arguments,
                Err(_) => return refused("invalid arguments"),
            },
        };
        let authorization = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if tools::needs_sign_in(&call.name) && authorization.is_empty() {
            return Outcome::SignInNeeded;
        }
        if call.name == "book_stay"
            && let Err(message) = self.check_booking(authorization, &arguments)
        {
            return refused(message);
        }
        let request = match tools::route(&call.name, &arguments) {
            Ok(request) => request,
            Err(message) => return refused(message),
        };
        let Some((status, body)) = self.api.send(request, headers).await else {
            return refused("service unavailable");
        };
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Outcome::SignInNeeded;
        }
        if status.is_client_error() || status.is_server_error() {
            return refused(&body);
        }
        if !status.is_success() {
            return refused("service unavailable");
        }
        if call.name == "get_quote" && !authorization.is_empty() {
            let confirmed = self.with_confirmation(&body, authorization, &arguments);
            return Outcome::Done(text(&confirmed, false));
        }
        Outcome::Done(text(&body, false))
    }

    fn check_booking(
        &self,
        authorization: &str,
        arguments: &Arguments,
    ) -> Result<(), &'static str> {
        if arguments.guest_confirmed != Some(true) {
            return Err(
                "Not booked. Show the guest the quote total and ask them to confirm, then call again with guest_confirmed=true.",
            );
        }
        let token = arguments.confirmation_token.as_deref().unwrap_or("");
        let Some(total) = arguments.expected_total_cents.filter(|_| !token.is_empty()) else {
            return Err(
                "Not booked. Call get_quote first, then pass its total_cents as expected_total_cents and its confirmation_token.",
            );
        };
        self.confirmations
            .check(&quote(authorization, arguments, total), token, now())
            .map_err(|refusal| match refusal {
                Refusal::Expired => {
                    "Not booked. The quote expired. Call get_quote again and show the guest the new total."
                }
                Refusal::Mismatch => {
                    "Not booked. The confirmation does not match this listing, these dates or this price. Call get_quote again."
                }
            })
    }

    fn with_confirmation(&self, body: &str, authorization: &str, arguments: &Arguments) -> String {
        let Ok(Value::Object(mut fields)) = serde_json::from_str::<Value>(body) else {
            return body.to_owned();
        };
        let Some(total) = fields.get("total_cents").and_then(Value::as_i64) else {
            return body.to_owned();
        };
        let token = self
            .confirmations
            .issue(&quote(authorization, arguments, total), now());
        fields.insert("confirmation_token".into(), token.into());
        fields.insert(
            "confirmation_valid_minutes".into(),
            (VALID_SECONDS / 60).into(),
        );
        Value::Object(fields).to_string()
    }
}

fn quote<'a>(authorization: &'a str, arguments: &'a Arguments, total_cents: i64) -> Quote<'a> {
    Quote {
        authorization,
        listing_id: arguments.listing_id.as_deref().unwrap_or(""),
        check_in: arguments.check_in.as_deref().unwrap_or(""),
        check_out: arguments.check_out.as_deref().unwrap_or(""),
        total_cents,
    }
}

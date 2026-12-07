use std::sync::Arc;

use axum::body::Body;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};

use super::{Error, Interpreter, Query};
use crate::web;

const MAX_REQUEST_BYTES: usize = 4 << 10;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct InterpretRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    query: String,
    #[serde(deserialize_with = "web::null_as_default")]
    today: String,
}

fn write<T: Serialize>(status: StatusCode, body: &T) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(body),
    )
        .into_response()
}

fn failure(status: StatusCode, message: &str) -> Response {
    write(status, &serde_json::json!({ "error": message }))
}

pub async fn interpret(State(interpreter): State<Arc<dyn Interpreter>>, body: Body) -> Response {
    let request: Option<InterpretRequest> = web::read_body(body, MAX_REQUEST_BYTES)
        .await
        .and_then(|bytes| web::decode(&bytes));
    let Some(request) = request else {
        return failure(StatusCode::BAD_REQUEST, "invalid JSON request");
    };
    let query = Query {
        text: request.query,
        today: request.today,
    };
    match interpreter.interpret(query).await {
        Ok(interpretation) => write(StatusCode::OK, &interpretation),
        Err(Error::InvalidQuery) => failure(
            StatusCode::BAD_REQUEST,
            "Describe your stay in 300 characters or fewer.",
        ),
        Err(Error::NotUnderstood(_)) => failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "We couldn't read that search. Try a place, dates or guests.",
        ),
        Err(error) => {
            tracing::error!(%error, "search assistant");
            failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Smart search is unavailable right now.",
            )
        }
    }
}

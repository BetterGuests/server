use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use uuid::Uuid;

use super::{Error, PostgresStore};
use crate::web::{self, CurrentUser};

const MAX_REQUEST_BYTES: usize = 8 << 10;
const LONGEST_REASON: usize = 1000;

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Answer {
    ours: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Objection {
    #[serde(deserialize_with = "web::null_as_default")]
    reason: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Settlement {
    refund: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Cleaning {
    cleaning_cents: Option<i64>,
}

pub async fn overview(
    State(store): State<Arc<PostgresStore>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    match store.overview(host_id).await {
        Ok(overview) => web::json(StatusCode::OK, &overview),
        Err(error) => fail(&error),
    }
}

pub async fn answer(
    State(store): State<Arc<PostgresStore>>,
    CurrentUser(host_id): CurrentUser,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let Some(ours) = read::<Answer>(body).await.and_then(|answer| answer.ours) else {
        return invalid();
    };
    match booking_id(&id) {
        Ok(id) => finish(store.answer(host_id, id, ours).await),
        Err(error) => fail(&error),
    }
}

pub async fn dispute(
    State(store): State<Arc<PostgresStore>>,
    CurrentUser(host_id): CurrentUser,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let Some(objection) = read::<Objection>(body).await else {
        return invalid();
    };
    let reason = objection.reason.trim();
    if reason.is_empty() || reason.chars().count() > LONGEST_REASON {
        return fail(&Error::InvalidReason);
    }
    match booking_id(&id) {
        Ok(id) => finish(store.dispute(host_id, id, reason).await),
        Err(error) => fail(&error),
    }
}

pub async fn disputes(
    State(store): State<Arc<PostgresStore>>,
    CurrentUser(admin_id): CurrentUser,
) -> Response {
    match store.for_the_team(admin_id).await {
        Ok(view) => web::json(StatusCode::OK, &view),
        Err(error) => fail(&error),
    }
}

pub async fn settle_dispute(
    State(store): State<Arc<PostgresStore>>,
    CurrentUser(admin_id): CurrentUser,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let Some(refund) = read::<Settlement>(body)
        .await
        .and_then(|settlement| settlement.refund)
    else {
        return invalid();
    };
    match booking_id(&id) {
        Ok(id) => finish(store.settle_dispute(admin_id, id, refund).await),
        Err(error) => fail(&error),
    }
}

pub async fn set_cleaning(
    State(store): State<Arc<PostgresStore>>,
    CurrentUser(admin_id): CurrentUser,
    Path(id): Path<String>,
    body: Body,
) -> Response {
    let Some(cents) = read::<Cleaning>(body)
        .await
        .and_then(|cleaning| cleaning.cleaning_cents)
    else {
        return invalid();
    };
    match booking_id(&id) {
        Ok(id) => finish(store.set_cleaning(admin_id, id, cents).await),
        Err(error) => fail(&error),
    }
}

async fn read<T: serde::de::DeserializeOwned + Default>(body: Body) -> Option<T> {
    let bytes = web::read_body(body, MAX_REQUEST_BYTES).await?;
    web::decode(&bytes)
}

fn booking_id(id: &str) -> Result<Uuid, Error> {
    Uuid::parse_str(id).map_err(|_| Error::NotFound)
}

fn invalid() -> Response {
    web::error(StatusCode::BAD_REQUEST, "invalid JSON request")
}

fn finish(outcome: Result<(), Error>) -> Response {
    match outcome {
        Ok(()) => web::no_content(),
        Err(error) => fail(&error),
    }
}

fn fail(error: &Error) -> Response {
    let status = match error {
        Error::NotFound => StatusCode::NOT_FOUND,
        Error::InvalidReason => StatusCode::BAD_REQUEST,
        _ => {
            tracing::error!(%error, "Bookings on host sites");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error(status, &error.to_string())
}

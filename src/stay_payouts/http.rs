use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Serialize;
use uuid::Uuid;

use super::{Error, HostPayout, Service};
use crate::web::{self, CurrentUser};

const NOT_FOUND: &str = "payout not found";

#[derive(Serialize)]
struct Overview {
    payouts: Vec<HostPayout>,
}

#[derive(Serialize)]
struct Link {
    url: String,
}

fn failed(error: &Error) -> Response {
    tracing::error!(%error, "Read host payouts");
    web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong")
}

pub async fn overview(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    match service.payouts_of(host_id).await {
        Ok(payouts) => web::json(StatusCode::OK, &Overview { payouts }),
        Err(error) => failed(&error),
    }
}

pub async fn one(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
    Path(booking_id): Path<String>,
) -> Response {
    let Ok(booking_id) = Uuid::parse_str(&booking_id) else {
        return web::error(StatusCode::NOT_FOUND, NOT_FOUND);
    };
    match service.payout_of(host_id, booking_id).await {
        Ok(Some(payout)) => web::json(StatusCode::OK, &payout),
        Ok(None) => web::error(StatusCode::NOT_FOUND, NOT_FOUND),
        Err(error) => failed(&error),
    }
}

pub async fn bank_details(
    State(service): State<Arc<Service>>,
    CurrentUser(host_id): CurrentUser,
) -> Response {
    match service.bank_details_link(host_id).await {
        Ok(Some(url)) => web::json(StatusCode::OK, &Link { url }),
        Ok(None) => web::error_with_code(
            StatusCode::CONFLICT,
            "sign up to get paid first",
            "sign_up_first",
        ),
        Err(error) => {
            tracing::error!(%host_id, %error, "Open bank details");
            web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not reach Stripe, try again",
            )
        }
    }
}

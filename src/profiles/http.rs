use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use uuid::Uuid;

use super::{BannerManager, Error, PublicReader};
use crate::web::{self, CurrentUser};

const MAX_BODY_BYTES: usize = 1 << 12;

pub struct ProfileHandlers {
    pub banners: Arc<dyn BannerManager>,
    pub public: Option<Arc<dyn PublicReader>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct UploadRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    content_type: String,
    #[serde(deserialize_with = "web::null_as_default")]
    size_bytes: i64,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SaveRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    banner_key: String,
}

async fn request_body<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    let invalid = || web::error(StatusCode::BAD_REQUEST, "invalid JSON request");
    let bytes = web::read_body(body, MAX_BODY_BYTES)
        .await
        .ok_or_else(invalid)?;
    web::decode_first(&bytes)
        .filter(|(_, rest)| matches!(rest.first(), None | Some(b']' | b'}')))
        .map(|(request, _)| request)
        .ok_or_else(invalid)
}

fn service_error(error: Error) -> Response {
    let status = match error {
        Error::UploadsDisabled => StatusCode::SERVICE_UNAVAILABLE,
        Error::BannerRejected | Error::InvalidBannerKey | Error::BannerNotUploaded => {
            StatusCode::BAD_REQUEST
        }
        _ => {
            tracing::error!(%error, "Profile request");
            return web::error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not complete request",
            );
        }
    };
    web::error(status, &error.to_string())
}

pub async fn get_banner(
    State(handlers): State<Arc<ProfileHandlers>>,
    CurrentUser(user_id): CurrentUser,
) -> Response {
    match handlers.banners.banner(user_id).await {
        Ok(banner) => web::json(StatusCode::OK, &banner),
        Err(error) => service_error(error),
    }
}

pub async fn request_upload(
    State(handlers): State<Arc<ProfileHandlers>>,
    CurrentUser(user_id): CurrentUser,
    body: Body,
) -> Response {
    let request: UploadRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let ticket = handlers
        .banners
        .request_banner_upload(user_id, &request.content_type, request.size_bytes)
        .await;
    match ticket {
        Ok(ticket) => web::json(StatusCode::CREATED, &ticket),
        Err(error) => service_error(error),
    }
}

pub async fn save_banner(
    State(handlers): State<Arc<ProfileHandlers>>,
    CurrentUser(user_id): CurrentUser,
    body: Body,
) -> Response {
    let request: SaveRequest = match request_body(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match handlers
        .banners
        .save_banner(user_id, &request.banner_key)
        .await
    {
        Ok(banner) => web::json(StatusCode::OK, &banner),
        Err(error) => service_error(error),
    }
}

pub async fn remove_banner(
    State(handlers): State<Arc<ProfileHandlers>>,
    CurrentUser(user_id): CurrentUser,
) -> Response {
    match handlers.banners.remove_banner(user_id).await {
        Ok(()) => web::no_content(),
        Err(error) => service_error(error),
    }
}

fn profile_not_found() -> Response {
    web::error(StatusCode::NOT_FOUND, &Error::ProfileNotFound.to_string())
}

async fn write_public_profile(handlers: &ProfileHandlers, user_id: Uuid) -> Response {
    let Some(public) = &handlers.public else {
        return profile_not_found();
    };
    match public.public(user_id).await {
        Ok(profile) => web::json(StatusCode::OK, &profile),
        Err(Error::ProfileNotFound) => profile_not_found(),
        Err(error) => service_error(error),
    }
}

pub async fn get_public_profile(
    State(handlers): State<Arc<ProfileHandlers>>,
    Path(user_id): Path<String>,
) -> Response {
    match Uuid::parse_str(&user_id) {
        Ok(user_id) => write_public_profile(&handlers, user_id).await,
        Err(_) => profile_not_found(),
    }
}

pub async fn get_own_profile(
    State(handlers): State<Arc<ProfileHandlers>>,
    CurrentUser(user_id): CurrentUser,
) -> Response {
    write_public_profile(&handlers, user_id).await
}

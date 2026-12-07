use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use http_body::Body as _;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::value::RawValue;
use uuid::Uuid;

use super::{
    Draft, Error, MAX_REQUEST_BODY_BYTES, SavedStay, Shelf, Upload, Wishlist, objects, timestamp,
};
use crate::web::{self, CurrentUser};

const CODE_INVALID_REQUEST: &str = "invalid_request";
const CODE_INVALID_NAME: &str = "invalid_wishlist_name";
const CODE_REQUEST_TOO_LARGE: &str = "request_too_large";
const CODE_WISHLIST_NOT_FOUND: &str = "wishlist_not_found";
const CODE_LISTING_NOT_FOUND: &str = "listing_not_found";
const CODE_WISHLIST_LIMIT: &str = "wishlist_limit";
const CODE_WISHLIST_FULL: &str = "wishlist_full";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RenameRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    name: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AddStayRequest {
    #[serde(deserialize_with = "timestamp")]
    saved_at: Option<DateTime<Utc>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ImportRequest {
    #[serde(deserialize_with = "objects")]
    wishlists: Vec<Upload>,
}

fn fail(error: &Error) -> Response {
    let (status, code) = match error {
        Error::InvalidWishlist => (StatusCode::BAD_REQUEST, CODE_INVALID_REQUEST),
        Error::InvalidName => (StatusCode::BAD_REQUEST, CODE_INVALID_NAME),
        Error::WishlistNotFound => (StatusCode::NOT_FOUND, CODE_WISHLIST_NOT_FOUND),
        Error::ListingNotFound => (StatusCode::NOT_FOUND, CODE_LISTING_NOT_FOUND),
        Error::TooManyWishlists => (StatusCode::CONFLICT, CODE_WISHLIST_LIMIT),
        Error::WishlistFull => (StatusCode::CONFLICT, CODE_WISHLIST_FULL),
        Error::Database(..) | Error::Other(_) => {
            tracing::error!(%error, "Wishlist request");
            return web::error(StatusCode::INTERNAL_SERVER_ERROR, "something went wrong");
        }
    };
    web::error_with_code(status, &error.to_string(), code)
}

fn finish(outcome: Result<(), Error>) -> Response {
    match outcome {
        Ok(()) => web::no_content(),
        Err(error) => fail(&error),
    }
}

fn wishlist_response(status: StatusCode, wishlist: &Wishlist) -> Response {
    web::json(status, &serde_json::json!({ "wishlist": wishlist }))
}

fn wishlists_response(wishlists: &[Wishlist]) -> Response {
    web::json(
        StatusCode::OK,
        &serde_json::json!({ "wishlists": wishlists }),
    )
}

fn wishlist(value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| fail(&Error::WishlistNotFound))
}

fn listing(value: &str) -> Result<Uuid, Response> {
    Uuid::parse_str(value).map_err(|_| fail(&Error::ListingNotFound))
}

fn invalid(message: &str) -> Response {
    web::error_with_code(StatusCode::BAD_REQUEST, message, CODE_INVALID_REQUEST)
}

async fn read_up_to_limit(body: Body) -> Option<(Vec<u8>, bool)> {
    let mut chunks = body.into_data_stream();
    let mut read = Vec::new();
    while let Some(chunk) = chunks.next().await {
        read.extend_from_slice(&chunk.ok()?);
        if read.len() > MAX_REQUEST_BODY_BYTES {
            read.truncate(MAX_REQUEST_BODY_BYTES);
            return Some((read, true));
        }
    }
    Some((read, false))
}

async fn decode<T: DeserializeOwned + Default>(body: Body) -> Result<T, Response> {
    let Some((bytes, too_large)) = read_up_to_limit(body).await else {
        return Err(invalid("invalid JSON request"));
    };
    if let Some((object, rest)) = web::decode_first::<T>(&bytes) {
        return if rest.is_empty() && !too_large {
            Ok(object)
        } else {
            Err(invalid("request body must contain one JSON object"))
        };
    }
    let unfinished = serde_json::Deserializer::from_slice(&bytes)
        .into_iter::<&RawValue>()
        .next()
        .is_none_or(|value| value.is_err_and(|error| error.is_eof()));
    if too_large && unfinished {
        return Err(web::error_with_code(
            StatusCode::PAYLOAD_TOO_LARGE,
            "that request is too large",
            CODE_REQUEST_TOO_LARGE,
        ));
    }
    Err(invalid("invalid JSON request"))
}

pub async fn list_wishlists(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
) -> Response {
    match shelf.list(owner_id).await {
        Ok(found) => wishlists_response(&found),
        Err(error) => fail(&error),
    }
}

pub async fn save_wishlist(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
    Path(wishlist_id): Path<String>,
    body: Body,
) -> Response {
    let Ok(wishlist_id) = Uuid::parse_str(&wishlist_id) else {
        return fail(&Error::InvalidWishlist);
    };
    let draft: Draft = match decode(body).await {
        Ok(draft) => draft,
        Err(response) => return response,
    };
    match shelf.save(owner_id, wishlist_id, draft).await {
        Ok((saved, true)) => wishlist_response(StatusCode::CREATED, &saved),
        Ok((saved, false)) => wishlist_response(StatusCode::OK, &saved),
        Err(error) => fail(&error),
    }
}

pub async fn rename_wishlist(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
    Path(wishlist_id): Path<String>,
    body: Body,
) -> Response {
    let wishlist_id = match wishlist(&wishlist_id) {
        Ok(wishlist_id) => wishlist_id,
        Err(response) => return response,
    };
    let request: RenameRequest = match decode(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match shelf.rename(owner_id, wishlist_id, &request.name).await {
        Ok(renamed) => wishlist_response(StatusCode::OK, &renamed),
        Err(error) => fail(&error),
    }
}

pub async fn delete_wishlist(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
    Path(wishlist_id): Path<String>,
) -> Response {
    match wishlist(&wishlist_id) {
        Ok(wishlist_id) => finish(shelf.delete(owner_id, wishlist_id).await),
        Err(response) => response,
    }
}

fn wishlist_and_listing(wishlist_id: &str, listing_id: &str) -> Result<(Uuid, Uuid), Response> {
    Ok((wishlist(wishlist_id)?, listing(listing_id)?))
}

pub async fn add_wishlist_stay(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
    Path((wishlist_id, listing_id)): Path<(String, String)>,
    body: Body,
) -> Response {
    let (wishlist_id, listing_id) = match wishlist_and_listing(&wishlist_id, &listing_id) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    let request = if body.size_hint().exact() == Some(0) {
        AddStayRequest::default()
    } else {
        match decode(body).await {
            Ok(request) => request,
            Err(response) => return response,
        }
    };
    let stay = SavedStay {
        listing_id,
        saved_at: request.saved_at,
    };
    match shelf.add_stay(owner_id, wishlist_id, stay).await {
        Ok(updated) => wishlist_response(StatusCode::OK, &updated),
        Err(error) => fail(&error),
    }
}

pub async fn remove_wishlist_stay(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
    Path((wishlist_id, listing_id)): Path<(String, String)>,
) -> Response {
    match wishlist_and_listing(&wishlist_id, &listing_id) {
        Ok((wishlist_id, listing_id)) => {
            finish(shelf.remove_stay(owner_id, wishlist_id, listing_id).await)
        }
        Err(response) => response,
    }
}

pub async fn remove_stay_everywhere(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
    Path(listing_id): Path<String>,
) -> Response {
    match listing(&listing_id) {
        Ok(listing_id) => finish(shelf.remove_everywhere(owner_id, listing_id).await),
        Err(response) => response,
    }
}

pub async fn import_wishlists(
    State(shelf): State<Arc<dyn Shelf>>,
    CurrentUser(owner_id): CurrentUser,
    body: Body,
) -> Response {
    let request: ImportRequest = match decode(body).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    match shelf.import(owner_id, request.wishlists).await {
        Ok(all) => wishlists_response(&all),
        Err(error) => fail(&error),
    }
}

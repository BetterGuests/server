use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::NaiveDate;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    Address, Amenity, CreateListingInput, CreateListingPhotoInput, Error, FeaturedReader,
    HostListingReader, HouseRule, ListingCreator, ListingPublisher, ListingSearcher, ListingStatus,
    ListingType, MediaManager, PropertyType, PublicListing, PublishedListingReader, SearchBox,
    SearchCounts, SearchFilter, SearchPoint, SearchStatus, placement_min_tier,
};
use crate::destinations::{self, Destination, Resolver, Suggester, Suggestion};
use crate::web::{self, MaybeUser};

const MAX_CREATE_BYTES: usize = 1 << 20;
const MAX_MEDIA_BYTES: usize = 1 << 16;
const MAX_SEARCH_TEXT_LENGTH: usize = 120;
const MAX_SEARCH_GUESTS: i64 = 50;
const MAX_SEARCH_NIGHTS: i64 = 365;
const CARD_REQUIRED_CODE: &str = "card_required";
const CARD_DECLINED_CODE: &str = "card_declined";
const PUBLIC_CACHE: &str = "public, max-age=60";

#[derive(Default)]
pub struct ListingApi {
    creator: Option<Arc<dyn ListingCreator>>,
    publisher: Option<Arc<dyn ListingPublisher>>,
    public_reader: Option<Arc<dyn PublishedListingReader>>,
    manager: Option<Arc<dyn MediaManager>>,
    host_reader: Option<Arc<dyn HostListingReader>>,
    searcher: Option<Arc<dyn ListingSearcher>>,
    resolver: Option<Arc<dyn Resolver>>,
    suggester: Option<Arc<dyn Suggester>>,
    featured: Option<Arc<dyn FeaturedReader>>,
}

impl ListingApi {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_creator(mut self, creator: Arc<dyn ListingCreator>) -> Self {
        self.creator = Some(creator);
        self
    }

    pub fn with_publisher(mut self, publisher: Arc<dyn ListingPublisher>) -> Self {
        self.publisher = Some(publisher);
        self
    }

    pub fn with_public_reader(mut self, reader: Arc<dyn PublishedListingReader>) -> Self {
        self.public_reader = Some(reader);
        self
    }

    pub fn with_media(mut self, manager: Arc<dyn MediaManager>) -> Self {
        self.manager = Some(manager);
        self
    }

    pub fn with_host_reader(mut self, reader: Arc<dyn HostListingReader>) -> Self {
        self.host_reader = Some(reader);
        self
    }

    pub fn with_search(
        mut self,
        searcher: Arc<dyn ListingSearcher>,
        resolver: Arc<dyn Resolver>,
        suggester: Arc<dyn Suggester>,
    ) -> Self {
        self.searcher = Some(searcher);
        self.resolver = Some(resolver);
        self.suggester = Some(suggester);
        self
    }

    pub fn with_featured(mut self, featured: Arc<dyn FeaturedReader>) -> Self {
        self.featured = Some(featured);
        self
    }
}

type Api = State<Arc<ListingApi>>;
type Params = Path<HashMap<String, String>>;

fn wired<T: ?Sized>(part: &Option<Arc<T>>) -> Result<&T, Response> {
    part.as_deref().ok_or_else(|| {
        failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not complete request",
        )
    })
}

fn write<T: Serialize + ?Sized>(
    status: StatusCode,
    cache_control: Option<&'static str>,
    body: &T,
) -> Response {
    let mut response = (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        web::encode(body),
    )
        .into_response();
    if let Some(value) = cache_control {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static(value),
        );
    }
    response
}

fn failure(status: StatusCode, message: &str) -> Response {
    write(status, None, &serde_json::json!({ "error": message }))
}

fn signed_in(user: MaybeUser) -> Result<Uuid, Response> {
    user.0
        .ok_or_else(|| failure(StatusCode::UNAUTHORIZED, web::AUTHENTICATION_REQUIRED))
}

fn path_id(params: &HashMap<String, String>, name: &str) -> Option<Uuid> {
    params
        .get(name)
        .and_then(|value| Uuid::parse_str(value).ok())
}

fn host_and_listing(
    user: MaybeUser,
    params: &HashMap<String, String>,
) -> Result<(Uuid, Uuid), Response> {
    let host_id = signed_in(user)?;
    let listing_id = path_id(params, "listing_id")
        .ok_or_else(|| failure(StatusCode::NOT_FOUND, "listing not found"))?;
    Ok((host_id, listing_id))
}

async fn one_object<T: DeserializeOwned + Default>(
    body: Body,
    limit: usize,
) -> Result<T, Response> {
    let invalid = || failure(StatusCode::BAD_REQUEST, "invalid JSON request");
    let bytes = web::read_body(body, limit).await.ok_or_else(invalid)?;
    let (object, rest) = web::decode_first(&bytes).ok_or_else(invalid)?;
    if !rest.is_empty() {
        return Err(failure(
            StatusCode::BAD_REQUEST,
            "request body must contain one JSON object",
        ));
    }
    Ok(object)
}

fn values<T: Default>(items: Vec<Option<T>>) -> Vec<T> {
    items.into_iter().map(Option::unwrap_or_default).collect()
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AddressRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    line1: String,
    #[serde(deserialize_with = "web::null_as_default")]
    line2: String,
    #[serde(deserialize_with = "web::null_as_default")]
    city: String,
    #[serde(deserialize_with = "web::null_as_default")]
    region: String,
    #[serde(deserialize_with = "web::null_as_default")]
    postal_code: String,
    #[serde(deserialize_with = "web::null_as_default")]
    country_code: String,
    #[serde(deserialize_with = "web::null_as_default")]
    latitude: f64,
    #[serde(deserialize_with = "web::null_as_default")]
    longitude: f64,
    #[serde(deserialize_with = "web::null_as_default")]
    place_id: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RuleRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    title: String,
    #[serde(deserialize_with = "web::null_as_default")]
    description: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PhotoRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    object_key: String,
    #[serde(deserialize_with = "web::null_as_default")]
    alt_text: String,
    #[serde(deserialize_with = "web::null_as_default")]
    position: i64,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct CreateRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    title: String,
    #[serde(deserialize_with = "web::null_as_default")]
    description: String,
    #[serde(deserialize_with = "web::null_as_default")]
    address: AddressRequest,
    #[serde(rename = "type", deserialize_with = "web::null_as_default")]
    listing_type: ListingType,
    #[serde(deserialize_with = "web::null_as_default")]
    property_type: PropertyType,
    #[serde(deserialize_with = "web::null_as_default")]
    max_guests: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    minimum_age_to_book: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    bedrooms: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    beds: i64,
    #[serde(deserialize_with = "web::null_as_default")]
    bathrooms: f64,
    #[serde(deserialize_with = "web::null_as_default")]
    amenities: Vec<Option<Amenity>>,
    #[serde(deserialize_with = "web::null_as_default")]
    photos: Vec<Option<PhotoRequest>>,
    rules: Option<Vec<Option<RuleRequest>>>,
}

fn house_rules(rules: Vec<Option<RuleRequest>>) -> Vec<HouseRule> {
    values(rules)
        .into_iter()
        .map(|rule| HouseRule {
            title: rule.title,
            description: rule.description,
        })
        .collect()
}

impl From<CreateRequest> for CreateListingInput {
    fn from(request: CreateRequest) -> Self {
        let address = request.address;
        Self {
            title: request.title,
            description: request.description,
            address: Address {
                line1: address.line1,
                line2: address.line2,
                city: address.city,
                region: address.region,
                postal_code: address.postal_code,
                country_code: address.country_code,
                latitude: address.latitude,
                longitude: address.longitude,
                place_id: address.place_id,
            },
            listing_type: request.listing_type,
            property_type: request.property_type,
            max_guests: request.max_guests,
            minimum_age_to_book: request.minimum_age_to_book,
            bedrooms: request.bedrooms,
            beds: request.beds,
            bathrooms: request.bathrooms,
            amenities: values(request.amenities),
            photos: values(request.photos)
                .into_iter()
                .map(|photo| CreateListingPhotoInput {
                    object_key: photo.object_key,
                    alt_text: photo.alt_text,
                    position: photo.position,
                })
                .collect(),
            rules: request.rules.map(house_rules),
        }
    }
}

pub async fn create_listing(State(api): Api, user: MaybeUser, body: Body) -> Response {
    let host_id = match signed_in(user) {
        Ok(host_id) => host_id,
        Err(response) => return response,
    };
    let request: CreateRequest = match one_object(body, MAX_CREATE_BYTES).await {
        Ok(request) => request,
        Err(response) => return response,
    };
    let creator = match wired(&api.creator) {
        Ok(creator) => creator,
        Err(response) => return response,
    };
    match creator.create_listing(host_id, request.into()).await {
        Ok(listing) => {
            let mut response = write(StatusCode::CREATED, None, &listing);
            if let Ok(location) =
                header::HeaderValue::from_str(&format!("/api/v1/listings/{}", listing.id))
            {
                response.headers_mut().insert(header::LOCATION, location);
            }
            response
        }
        Err(error) if error.is_invalid_listing() => {
            failure(StatusCode::BAD_REQUEST, &error.to_string())
        }
        Err(error @ (Error::PropertySystemRequired | Error::CardRequired)) => {
            failure(StatusCode::FORBIDDEN, &error.to_string())
        }
        Err(error) => {
            tracing::error!(%error, "create listing");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not create listing",
            )
        }
    }
}

pub async fn publish_listing(State(api): Api, user: MaybeUser, Path(params): Params) -> Response {
    let (host_id, listing_id) = match host_and_listing(user, &params) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    let publisher = match wired(&api.publisher) {
        Ok(publisher) => publisher,
        Err(response) => return response,
    };
    let Err(error) = publisher.publish_listing(host_id, listing_id).await else {
        return write(
            StatusCode::OK,
            None,
            &serde_json::json!({
                "id": listing_id.to_string(),
                "status": ListingStatus::PUBLISHED,
            }),
        );
    };
    let status = match error {
        Error::ListingNotFound => StatusCode::NOT_FOUND,
        Error::CardRequired => {
            return web::error_with_code(
                StatusCode::FORBIDDEN,
                &error.to_string(),
                CARD_REQUIRED_CODE,
            );
        }
        Error::CardDeclined => {
            return web::error_with_code(
                StatusCode::FORBIDDEN,
                &error.to_string(),
                CARD_DECLINED_CODE,
            );
        }
        Error::NotListingOwner
        | Error::VerificationRequired
        | Error::PropertySystemRequired
        | Error::PriceRequired
        | Error::PhotoRequired => StatusCode::FORBIDDEN,
        Error::DuplicateListing => StatusCode::CONFLICT,
        Error::PhotosRefused | Error::PhotosInReview => StatusCode::UNPROCESSABLE_ENTITY,
        Error::PhotosStillChecking => StatusCode::TOO_EARLY,
        Error::PhotoCheckFailed(_) => {
            tracing::error!(%error, "publish listing photo screening");
            return failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "we could not check your photos right now, try again",
            );
        }
        _ => {
            tracing::error!(%error, "publish listing");
            return failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not publish listing",
            );
        }
    };
    failure(status, &error.to_string())
}

#[derive(Serialize)]
struct Listed<'a, T> {
    listings: &'a T,
}

pub async fn list_host_listings(State(api): Api, user: MaybeUser) -> Response {
    let host_id = match signed_in(user) {
        Ok(host_id) => host_id,
        Err(response) => return response,
    };
    let reader = match wired(&api.host_reader) {
        Ok(reader) => reader,
        Err(response) => return response,
    };
    match reader.list_for_host(host_id).await {
        Ok(found) => write(
            StatusCode::OK,
            Some("private, no-store"),
            &Listed { listings: &found },
        ),
        Err(error) => {
            tracing::error!(%error, "list host listings");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load your listings",
            )
        }
    }
}

pub(super) fn unescape(value: &str) -> Option<String> {
    let mut bytes = value.bytes();
    let mut decoded = Vec::with_capacity(value.len());
    while let Some(byte) = bytes.next() {
        match byte {
            b'+' => decoded.push(b' '),
            b'%' => {
                let high = char::from(bytes.next()?).to_digit(16)?;
                let low = char::from(bytes.next()?).to_digit(16)?;
                decoded.push((high * 16 + low) as u8);
            }
            other => decoded.push(other),
        }
    }
    Some(String::from_utf8_lossy(&decoded).into_owned())
}

struct Query(String);

impl Query {
    fn get(&self, wanted: &str) -> String {
        self.0
            .split('&')
            .filter(|pair| !pair.is_empty() && !pair.contains(';'))
            .find_map(|pair| {
                let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
                let value = unescape(value)?;
                (unescape(name)? == wanted).then_some(value)
            })
            .unwrap_or_default()
    }

    fn trimmed(&self, wanted: &str) -> String {
        self.get(wanted).trim().to_owned()
    }
}

pub async fn featured(State(api): Api, RawQuery(query): RawQuery) -> Response {
    let query = Query(query.unwrap_or_default());
    let Some(min_tier) = placement_min_tier(&query.get("placement")) else {
        return failure(
            StatusCode::BAD_REQUEST,
            "placement must be search, map, home or saved",
        );
    };
    let raw = query.get("limit");
    let limit = if raw.is_empty() {
        0
    } else {
        match raw.parse() {
            Ok(limit) => limit,
            Err(_) => return failure(StatusCode::BAD_REQUEST, "limit must be a number"),
        }
    };
    let reader = match wired(&api.featured) {
        Ok(reader) => reader,
        Err(response) => return response,
    };
    match reader.list_featured(min_tier, limit).await {
        Ok(found) => write(
            StatusCode::OK,
            Some(PUBLIC_CACHE),
            &Listed { listings: &found },
        ),
        Err(error) => {
            tracing::error!(%error, "list featured listings");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load featured stays",
            )
        }
    }
}

pub async fn list_listings(State(api): Api) -> Response {
    let reader = match wired(&api.public_reader) {
        Ok(reader) => reader,
        Err(response) => return response,
    };
    match reader.list_published().await {
        Ok(found) => {
            let listings = (!found.is_empty()).then_some(found);
            write(
                StatusCode::OK,
                Some(PUBLIC_CACHE),
                &Listed {
                    listings: &listings,
                },
            )
        }
        Err(error) => {
            tracing::error!(%error, "list published listings");
            failure(StatusCode::INTERNAL_SERVER_ERROR, "could not load listings")
        }
    }
}

pub async fn get_listing(State(api): Api, Path(params): Params) -> Response {
    let Some(id) = path_id(&params, "listing_id") else {
        return failure(StatusCode::BAD_REQUEST, "invalid listing id");
    };
    let reader = match wired(&api.public_reader) {
        Ok(reader) => reader,
        Err(response) => return response,
    };
    match reader.get_published(id).await {
        Ok(listing) => write(StatusCode::OK, Some(PUBLIC_CACHE), &listing),
        Err(Error::ListingNotFound) => failure(StatusCode::NOT_FOUND, "listing not found"),
        Err(error) => {
            tracing::error!(%error, listing_id = %id, "get published listing");
            failure(StatusCode::INTERNAL_SERVER_ERROR, "could not load listing")
        }
    }
}

fn header_safe(url: &str) -> String {
    url.bytes()
        .map(|byte| {
            if byte.is_ascii() {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02x}")
            }
        })
        .collect()
}

fn html_escaped(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&#34;")
        .replace('\'', "&#39;")
}

fn redirect(method: &Method, url: &str) -> Response {
    let location = header_safe(url);
    let body = if *method == Method::GET {
        format!("<a href=\"{}\">Found</a>.\n\n", html_escaped(&location))
    } else {
        String::new()
    };
    let mut response = (StatusCode::FOUND, body).into_response();
    let headers = response.headers_mut();
    headers.remove(header::CONTENT_TYPE);
    if *method == Method::GET || *method == Method::HEAD {
        headers.insert(
            header::CONTENT_TYPE,
            header::HeaderValue::from_static("text/html; charset=utf-8"),
        );
    }
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static(PUBLIC_CACHE),
    );
    if let Ok(location) = header::HeaderValue::from_str(&location) {
        headers.insert(header::LOCATION, location);
    }
    response
}

pub async fn cover(State(api): Api, method: Method, Path(params): Params) -> Response {
    let Some(id) = path_id(&params, "listing_id") else {
        return failure(StatusCode::BAD_REQUEST, "invalid listing id");
    };
    let reader = match wired(&api.public_reader) {
        Ok(reader) => reader,
        Err(response) => return response,
    };
    let listing: Option<PublicListing> = match reader.get_published(id).await {
        Ok(listing) => Some(listing),
        Err(Error::ListingNotFound) => None,
        Err(error) => {
            tracing::error!(%error, listing_id = %id, "get listing cover");
            return failure(StatusCode::INTERNAL_SERVER_ERROR, "could not load photo");
        }
    };
    match listing
        .as_ref()
        .and_then(|listing| listing.photos.first())
        .filter(|photo| !photo.url.is_empty())
    {
        Some(photo) => redirect(&method, &photo.url),
        None => failure(StatusCode::NOT_FOUND, "photo not found"),
    }
}

fn media_error_status(error: &Error) -> StatusCode {
    match error {
        Error::ListingNotFound | Error::PhotoNotFound => StatusCode::NOT_FOUND,
        Error::NotListingOwner => StatusCode::FORBIDDEN,
        Error::PhotoAlreadyAdded | Error::TooManyPhotos | Error::LastPhoto => StatusCode::CONFLICT,
        Error::PhotoRejected
        | Error::InvalidPhotoKey
        | Error::PhotoNotUploaded
        | Error::InvalidPrice
        | Error::InvalidListing(_)
        | Error::ListingContact
        | Error::PhotoOrderMismatch
        | Error::InvalidMinimumNights
        | Error::InvalidBookingLink => StatusCode::BAD_REQUEST,
        Error::PhotoNotAllowed(_) | Error::PhotoTooLargeToCheck | Error::DuplicatePhoto => {
            StatusCode::UNPROCESSABLE_ENTITY
        }
        Error::UploadsDisabled | Error::PhotoCheckFailed(_) => StatusCode::SERVICE_UNAVAILABLE,
        Error::Context(_, source) | Error::Other(source) => source
            .downcast_ref::<Error>()
            .map_or(StatusCode::INTERNAL_SERVER_ERROR, media_error_status),
        _ => StatusCode::INTERNAL_SERVER_ERROR,
    }
}

pub(super) fn media_result<T: Serialize>(status: StatusCode, result: Result<T, Error>) -> Response {
    let error = match result {
        Ok(body) => return write(status, Some("no-store"), &body),
        Err(error) => error,
    };
    let code = media_error_status(&error);
    let mut message = error.to_string();
    if matches!(error, Error::PhotoCheckFailed(_)) {
        tracing::error!(%error, "listing photo screening");
        message = "we could not check that photo right now, try again".to_owned();
    }
    if code == StatusCode::INTERNAL_SERVER_ERROR {
        tracing::error!(%error, "listing media");
        message = "could not complete request".to_owned();
    }
    failure(code, &message)
}

struct MediaRequest<'a> {
    manager: &'a dyn MediaManager,
    host_id: Uuid,
    listing_id: Uuid,
}

fn media_request<'a>(
    api: &'a ListingApi,
    user: MaybeUser,
    params: &HashMap<String, String>,
) -> Result<MediaRequest<'a>, Response> {
    let (host_id, listing_id) = host_and_listing(user, params)?;
    Ok(MediaRequest {
        manager: wired(&api.manager)?,
        host_id,
        listing_id,
    })
}

pub async fn get_setup(State(api): Api, user: MaybeUser, Path(params): Params) -> Response {
    let media = match media_request(&api, user, &params) {
        Ok(media) => media,
        Err(response) => return response,
    };
    let setup = media.manager.setup(media.host_id, media.listing_id).await;
    media_result(StatusCode::OK, setup)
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
struct AddPhotoRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    photo_key: String,
    #[serde(deserialize_with = "web::null_as_default")]
    alt_text: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct OrderRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    photo_ids: Vec<Option<Uuid>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct PriceRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    nightly_cents: i64,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct MinimumNightsRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    minimum_nights: i64,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct BookingLinkRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    booking_url: String,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RulesRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    rules: Vec<Option<RuleRequest>>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct WordsRequest {
    #[serde(deserialize_with = "web::null_as_default")]
    title: String,
    #[serde(deserialize_with = "web::null_as_default")]
    description: String,
}

macro_rules! media_input {
    ($api:expr, $user:expr, $params:expr, $body:expr) => {{
        let media = match media_request(&$api, $user, &$params) {
            Ok(media) => media,
            Err(response) => return response,
        };
        match one_object($body, MAX_MEDIA_BYTES).await {
            Ok(request) => (media, request),
            Err(response) => return response,
        }
    }};
}

pub async fn request_photo_upload(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, UploadRequest) = media_input!(api, user, params, body);
    let ticket = media
        .manager
        .request_photo_upload(
            media.host_id,
            media.listing_id,
            &request.content_type,
            request.size_bytes,
        )
        .await;
    media_result(StatusCode::CREATED, ticket)
}

pub async fn add_photo(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, AddPhotoRequest) = media_input!(api, user, params, body);
    let setup = media
        .manager
        .add_photo(
            media.host_id,
            media.listing_id,
            &request.photo_key,
            &request.alt_text,
        )
        .await;
    media_result(StatusCode::CREATED, setup)
}

pub async fn remove_photo(State(api): Api, user: MaybeUser, Path(params): Params) -> Response {
    let media = match media_request(&api, user, &params) {
        Ok(media) => media,
        Err(response) => return response,
    };
    let Some(photo_id) = path_id(&params, "photo_id") else {
        return failure(StatusCode::NOT_FOUND, &Error::PhotoNotFound.to_string());
    };
    let setup = media
        .manager
        .remove_photo(media.host_id, media.listing_id, photo_id)
        .await;
    media_result(StatusCode::OK, setup)
}

pub async fn reorder_photos(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, OrderRequest) = media_input!(api, user, params, body);
    let photo_ids = values(request.photo_ids);
    let setup = media
        .manager
        .reorder_photos(media.host_id, media.listing_id, &photo_ids)
        .await;
    media_result(StatusCode::OK, setup)
}

pub async fn set_price(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, PriceRequest) = media_input!(api, user, params, body);
    let setup = media
        .manager
        .set_price(media.host_id, media.listing_id, request.nightly_cents)
        .await;
    media_result(StatusCode::OK, setup)
}

pub async fn set_minimum_nights(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, MinimumNightsRequest) = media_input!(api, user, params, body);
    let setup = media
        .manager
        .set_minimum_nights(media.host_id, media.listing_id, request.minimum_nights)
        .await;
    media_result(StatusCode::OK, setup)
}

pub async fn set_booking_link(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, BookingLinkRequest) = media_input!(api, user, params, body);
    let setup = media
        .manager
        .set_booking_url(media.host_id, media.listing_id, &request.booking_url)
        .await;
    media_result(StatusCode::OK, setup)
}

pub async fn set_words(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, WordsRequest) = media_input!(api, user, params, body);
    let setup = media
        .manager
        .set_words(
            media.host_id,
            media.listing_id,
            &request.title,
            &request.description,
        )
        .await;
    media_result(StatusCode::OK, setup)
}

pub async fn set_rules(
    State(api): Api,
    user: MaybeUser,
    Path(params): Params,
    body: Body,
) -> Response {
    let (media, request): (_, RulesRequest) = media_input!(api, user, params, body);
    let setup = media
        .manager
        .set_rules(media.host_id, media.listing_id, house_rules(request.rules))
        .await;
    media_result(StatusCode::OK, setup)
}

pub async fn delete_listing(State(api): Api, user: MaybeUser, Path(params): Params) -> Response {
    let (host_id, listing_id) = match host_and_listing(user, &params) {
        Ok(ids) => ids,
        Err(response) => return response,
    };
    let Some(deleter) = api.creator.as_deref().and_then(ListingCreator::deleter) else {
        return failure(StatusCode::NOT_FOUND, "deleting listings is not available");
    };
    match deleter.delete_listing(host_id, listing_id).await {
        Ok(()) => web::no_content(),
        Err(Error::ListingNotFound) => failure(StatusCode::NOT_FOUND, "listing not found"),
        Err(Error::NotListingOwner) => failure(
            StatusCode::FORBIDDEN,
            "only the host can delete this listing",
        ),
        Err(error) if error.is_listing_in_use() => {
            failure(StatusCode::CONFLICT, &error.to_string())
        }
        Err(error) => {
            tracing::error!(%error, "Delete listing");
            failure(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not delete listing",
            )
        }
    }
}

#[derive(Serialize)]
struct SearchResponse {
    status: SearchStatus,
    destination: Option<Destination>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    suggestions: Vec<Suggestion>,
    listings: Vec<PublicListing>,
    counts: SearchCounts,
}

pub(crate) fn parse_date(value: &str) -> Option<NaiveDate> {
    let bytes = value.as_bytes();
    let shaped = bytes.len() == 10
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        });
    if !shaped {
        return None;
    }
    NaiveDate::from_ymd_opt(
        value[..4].parse().ok()?,
        value[5..7].parse().ok()?,
        value[8..].parse().ok()?,
    )
}

fn coordinate(text: &str) -> Option<f64> {
    let value: f64 = text.trim().parse().ok()?;
    let overflowed = value.is_infinite() && !text.to_ascii_lowercase().contains("inf");
    (!overflowed).then_some(value)
}

fn search_filter(query: &Query) -> Result<SearchFilter, &'static str> {
    let mut filter = SearchFilter::default();
    let raw = query.trimmed("bbox");
    if !raw.is_empty() {
        let shape = "bbox must be west,south,east,north";
        let numbers: Option<Vec<f64>> = raw.split(',').map(coordinate).collect();
        let Some(&[west, south, east, north]) = numbers.as_deref() else {
            return Err(shape);
        };
        if south < -90.0
            || north > 90.0
            || south > north
            || west < -180.0
            || east > 180.0
            || west > east
        {
            return Err("bbox is outside the map");
        }
        filter.area = Some(SearchBox {
            west,
            south,
            east,
            north,
        });
        filter.center = Some(SearchPoint {
            latitude: (south + north) / 2.0,
            longitude: (west + east) / 2.0,
        });
    }
    let raw = query.trimmed("guests");
    if !raw.is_empty() {
        filter.guests = raw
            .parse()
            .ok()
            .filter(|guests| (1..=MAX_SEARCH_GUESTS).contains(guests))
            .ok_or("guests must be between 1 and 50")?;
    }
    let (check_in, check_out) = (query.trimmed("check_in"), query.trimmed("check_out"));
    if check_in.is_empty() != check_out.is_empty() {
        return Err("send both check_in and check_out");
    }
    if !check_in.is_empty() {
        let dates = parse_date(&check_in)
            .zip(parse_date(&check_out))
            .filter(|(start, end)| end > start && (*end - *start).num_days() <= MAX_SEARCH_NIGHTS);
        let (start, end) = dates.ok_or("dates must be YYYY-MM-DD with check_out after check_in")?;
        filter.check_in = Some(start);
        filter.check_out = Some(end);
    }
    Ok(filter)
}

pub async fn search(State(api): Api, RawQuery(query): RawQuery) -> Response {
    let query = Query(query.unwrap_or_default());
    let mut filter = match search_filter(&query) {
        Ok(filter) => filter,
        Err(message) => return failure(StatusCode::BAD_REQUEST, message),
    };
    let mut response = SearchResponse {
        status: SearchStatus::Ok,
        destination: None,
        suggestions: Vec::new(),
        listings: Vec::new(),
        counts: SearchCounts::default(),
    };
    let answer = |response: &SearchResponse| write(StatusCode::OK, Some(PUBLIC_CACHE), response);
    let failed = || failure(StatusCode::INTERNAL_SERVER_ERROR, "could not search");
    let text = query.trimmed("q");
    if text.len() > MAX_SEARCH_TEXT_LENGTH {
        return failure(StatusCode::BAD_REQUEST, "search is too long");
    }
    if !text.is_empty() && filter.area.is_none() {
        let resolver = match wired(&api.resolver) {
            Ok(resolver) => resolver,
            Err(response) => return response,
        };
        let destination = match resolver.resolve(&text).await {
            Ok(destination) => destination,
            Err(destinations::Error::UnknownDestination) => {
                response.status = SearchStatus::UnknownDestination;
                if let Some(suggester) = &api.suggester {
                    response.suggestions = suggester.suggest(&text).await.unwrap_or_default();
                }
                return answer(&response);
            }
            Err(destinations::Error::GeocoderUnavailable(_)) => {
                response.status = SearchStatus::GeocoderUnavailable;
                return answer(&response);
            }
            Err(error) => {
                tracing::error!(%error, "resolve search destination");
                return failed();
            }
        };
        filter.region = destination.region.clone();
        filter.center = Some(SearchPoint {
            latitude: destination.center.latitude,
            longitude: destination.center.longitude,
        });
        filter.area = destination.area.map(|area| SearchBox {
            west: area.west,
            south: area.south,
            east: area.east,
            north: area.north,
        });
        response.destination = Some(destination);
    }
    let searcher = match wired(&api.searcher) {
        Ok(searcher) => searcher,
        Err(response) => return response,
    };
    let result = match searcher.search(&filter).await {
        Ok(result) => result,
        Err(error) => {
            tracing::error!(%error, "search listings");
            return failed();
        }
    };
    response.listings = result.listings;
    response.counts = result.counts;
    if response.counts.in_area == 0 {
        response.status = SearchStatus::NoListingsInArea;
    } else if response.counts.fit_guests == 0 {
        response.status = SearchStatus::TooManyGuests;
    } else if response.counts.matching == 0 {
        response.status = SearchStatus::UnavailableForDates;
    }
    answer(&response)
}

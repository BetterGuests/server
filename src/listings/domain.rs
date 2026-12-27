use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use futures_util::future::BoxFuture;
use serde::{Serialize, Serializer};
use uuid::Uuid;

use super::{Amenity, BoxError, Error, HouseRuleOption, ListingSyncStore, PhotoFingerprint};
use crate::web;

macro_rules! string_type {
    ($name:ident) => {
        #[derive(
            Debug,
            Clone,
            Default,
            PartialEq,
            Eq,
            Hash,
            PartialOrd,
            Ord,
            serde::Serialize,
            serde::Deserialize,
        )]
        #[serde(transparent)]
        pub struct $name(std::borrow::Cow<'static, str>);

        impl $name {
            pub const fn fixed(value: &'static str) -> Self {
                Self(std::borrow::Cow::Borrowed(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn is_empty(&self) -> bool {
                self.0.is_empty()
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(std::borrow::Cow::Owned(value.to_owned()))
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(std::borrow::Cow::Owned(value))
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&self.0)
            }
        }
    };
}
pub(super) use string_type;

string_type!(PropertyType);
string_type!(ListingStatus);
string_type!(ListingType);
string_type!(PhotoScreening);
string_type!(PhotoRefusal);

impl PropertyType {
    pub const HOUSE: Self = Self::fixed("house");
    pub const APARTMENT: Self = Self::fixed("apartment");
    pub const CONDO: Self = Self::fixed("condo");
    pub const TOWNHOUSE: Self = Self::fixed("townhouse");
    pub const VILLA: Self = Self::fixed("villa");
    pub const CABIN: Self = Self::fixed("cabin");
    pub const COTTAGE: Self = Self::fixed("cottage");
    pub const UNIQUE: Self = Self::fixed("unique");
}

impl ListingStatus {
    pub const DRAFT: Self = Self::fixed("draft");
    pub const PUBLISHED: Self = Self::fixed("published");
    pub const PAUSED: Self = Self::fixed("paused");
}

impl ListingType {
    pub const ENTIRE_PLACE: Self = Self::fixed("entire_place");
    pub const PRIVATE_ROOM: Self = Self::fixed("private_room");
    pub const SHARED_ROOM: Self = Self::fixed("shared_room");
}

impl PhotoScreening {
    pub const PENDING: Self = Self::fixed("pending");
    pub const PASSED: Self = Self::fixed("passed");
    pub const REFUSED: Self = Self::fixed("refused");
    pub const REVIEW: Self = Self::fixed("review");
}

fn shown_screening<S: Serializer>(
    screening: &PhotoScreening,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if *screening == PhotoScreening::REVIEW {
        PhotoScreening::PENDING.serialize(serializer)
    } else {
        screening.serialize(serializer)
    }
}

impl PhotoRefusal {
    pub const EXPLICIT: Self = Self::fixed("it shows nudity or sexual content");
    pub const VIOLENT: Self = Self::fixed("it shows violence, weapons or drugs");
    pub const HATEFUL: Self = Self::fixed("it shows hateful or harassing content");
    pub const PERSONAL_INFORMATION: Self =
        Self::fixed("it shows personal documents or private details");
    pub const CONTACT_DETAILS: Self = Self::fixed("it advertises contact or payment details");
    pub const UNRELATED: Self = Self::fixed("it does not show your house or a room inside it");
    pub const UNSAFE: Self = Self::fixed("it did not pass our safety check");
    pub const NOT_A_PHOTO: Self = Self::fixed("it is not a JPEG, PNG or WebP photo");
}

const LARGEST_EXACT_INTEGER: f64 = 9_007_199_254_740_992.0;

fn number<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < LARGEST_EXACT_INTEGER {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Address {
    pub line1: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub line2: String,
    pub city: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub postal_code: String,
    pub country_code: String,
    #[serde(serialize_with = "number")]
    pub latitude: f64,
    #[serde(serialize_with = "number")]
    pub longitude: f64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub place_id: String,
}

pub trait TimeZoneFinder: Send + Sync {
    fn zone_at(&self, latitude: f64, longitude: f64) -> Option<String>;
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HouseRule {
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Listing {
    pub id: Uuid,
    pub host_id: Uuid,
    pub title: String,
    pub description: String,
    pub address: Address,
    #[serde(rename = "type")]
    pub listing_type: ListingType,
    pub property_type: PropertyType,
    pub max_guests: i64,
    pub minimum_age_to_book: i64,
    pub bedrooms: i64,
    pub beds: i64,
    #[serde(serialize_with = "number")]
    pub bathrooms: f64,
    pub amenities: Vec<Amenity>,
    pub photos: Vec<ListingPhoto>,
    pub rules: Option<Vec<HouseRule>>,
    pub status: ListingStatus,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "web::rfc3339")]
    pub updated_at: DateTime<Utc>,
    pub review_count: i64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reviews: Vec<Review>,
    #[serde(skip)]
    pub time_zone: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ListingPhoto {
    pub id: Uuid,
    #[serde(skip)]
    pub object_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub card_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub alt_text: String,
    pub position: i64,
    #[serde(serialize_with = "shown_screening")]
    pub screening: PhotoScreening,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub in_review: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<PhotoRefusal>,
    #[serde(skip)]
    pub fingerprint: PhotoFingerprint,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Review {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub booking_id: Uuid,
    pub guest_id: Uuid,
    pub rating: i64,
    pub comment: String,
    pub length_of_stay: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "web::rfc3339")]
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PublicLocation {
    pub city: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub region: String,
    pub country_code: String,
    #[serde(serialize_with = "number")]
    pub latitude: f64,
    #[serde(serialize_with = "number")]
    pub longitude: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ListingPrice {
    pub nightly_cents: i64,
    pub currency: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ListingRating {
    #[serde(serialize_with = "number")]
    pub average: f64,
    pub count: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PublicListing {
    pub id: Uuid,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub slug: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
    pub description: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host_avatar_url: String,
    pub location: PublicLocation,
    #[serde(rename = "type")]
    pub listing_type: ListingType,
    pub property_type: PropertyType,
    pub max_guests: i64,
    pub bedrooms: i64,
    pub beds: i64,
    #[serde(serialize_with = "number")]
    pub bathrooms: f64,
    pub minimum_nights: i64,
    pub check_in_time: String,
    pub check_out_time: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<ListingPrice>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rating: Option<ListingRating>,
    #[serde(skip_serializing_if = "is_zero")]
    pub top_percent: i64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub sponsored: bool,
    pub amenities: Vec<Amenity>,
    pub photos: Vec<ListingPhoto>,
    pub rules: Vec<HouseRule>,
    pub rules_set: bool,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub published_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub airbnb: Option<crate::airbnb_prices::AirbnbPrice>,
    #[serde(skip)]
    pub boost_tier: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct HostListing {
    pub id: Uuid,
    pub title: String,
    pub city: String,
    pub status: ListingStatus,
    #[serde(skip)]
    pub has_photos: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Setup {
    pub title: String,
    pub description: String,
    pub city: String,
    pub property_type: PropertyType,
    pub max_guests: i64,
    pub bedrooms: i64,
    pub beds: i64,
    #[serde(serialize_with = "number")]
    pub bathrooms: f64,
    pub check_in_time: String,
    pub check_out_time: String,
    pub rules: Vec<HouseRule>,
    pub rules_set: bool,
    pub rule_options: &'static [HouseRuleOption],
    pub status: ListingStatus,
    pub nightly_price_cents: i64,
    pub minimum_nights: i64,
    pub booking_url: String,
    pub booking_url_fills_dates: bool,
    pub photos: Vec<ListingPhoto>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PhotoTicket {
    pub upload_url: String,
    pub photo_key: String,
    pub content_type: String,
    #[serde(rename = "expires_in_seconds")]
    pub expires_in: i64,
    pub max_bytes: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectInfo {
    pub size: i64,
    pub content_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreeningVerdict {
    pub photo_id: Uuid,
    pub upload_key: String,
    pub screened_key: String,
    pub refusal: Option<PhotoRefusal>,
    pub needs_review: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CreateListingInput {
    pub title: String,
    pub description: String,
    pub address: Address,
    pub listing_type: ListingType,
    pub property_type: PropertyType,
    pub max_guests: i64,
    pub minimum_age_to_book: i64,
    pub bedrooms: i64,
    pub beds: i64,
    pub bathrooms: f64,
    pub amenities: Vec<Amenity>,
    pub photos: Vec<CreateListingPhotoInput>,
    pub rules: Option<Vec<HouseRule>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CreateListingPhotoInput {
    pub object_key: String,
    pub alt_text: String,
    pub position: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoToResize {
    pub host_id: Uuid,
    pub listing_id: Uuid,
    pub photo_id: Uuid,
    pub object_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoKeyChange {
    pub photo_id: Uuid,
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BackfillReport {
    pub photos: usize,
    pub already_sized: usize,
    pub kept_original: usize,
    pub resizable: usize,
    pub resized: usize,
    pub failed: usize,
    pub original_bytes: usize,
    pub card_bytes: usize,
    pub changes: Vec<PhotoKeyChange>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SearchFilter {
    pub area: Option<SearchBox>,
    pub region: String,
    pub center: Option<SearchPoint>,
    pub guests: i64,
    pub check_in: Option<NaiveDate>,
    pub check_out: Option<NaiveDate>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SearchBox {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SearchPoint {
    pub latitude: f64,
    pub longitude: f64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct SearchCounts {
    pub in_area: i64,
    pub fit_guests: i64,
    pub matching: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SearchResult {
    pub listings: Vec<PublicListing>,
    pub counts: SearchCounts,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchStatus {
    #[default]
    Ok,
    NoListingsInArea,
    TooManyGuests,
    UnavailableForDates,
    UnknownDestination,
    GeocoderUnavailable,
}

#[async_trait]
pub trait ListingStore: Send + Sync {
    async fn create(&self, user_id: Uuid, listing: &Listing) -> Result<(), Error>;

    fn remover(&self) -> Option<&dyn ListingDeleteStore> {
        None
    }

    fn archiver(&self) -> Option<&dyn ListingArchiveStore> {
        None
    }

    fn syncer(&self) -> Option<&dyn ListingSyncStore> {
        None
    }
}

#[async_trait]
pub trait ListingDeleteStore: Send + Sync {
    async fn delete_untouched(&self, user_id: Uuid, listing_id: Uuid)
    -> Result<Vec<String>, Error>;
}

#[async_trait]
pub trait ListingArchiveStore: Send + Sync {
    async fn archive(&self, user_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait ListingPublishStore: Send + Sync {
    async fn publish(&self, user_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait HostPms: Send + Sync {
    async fn connected(&self, host_id: Uuid) -> Result<bool, BoxError>;
    async fn has_checkout_page(&self, listing_id: Uuid) -> Result<bool, BoxError>;
}

#[async_trait]
pub trait HostCards: Send + Sync {
    async fn has_card(&self, host_id: Uuid) -> Result<bool, BoxError>;
    async fn on_hold(&self, host_id: Uuid) -> Result<bool, BoxError>;
}

#[async_trait]
pub trait HostVerifier: Send + Sync {
    async fn current_verification_id(&self, account_id: Uuid) -> Result<Option<Uuid>, BoxError>;
}

#[async_trait]
pub trait MediaStore: Send + Sync {
    async fn setup(&self, user_id: Uuid, listing_id: Uuid) -> Result<Setup, Error>;
    async fn add_photo(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        photo: &ListingPhoto,
    ) -> Result<(), Error>;
    async fn remove_photo(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        photo_id: Uuid,
    ) -> Result<String, Error>;
    async fn reorder_photos(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        photo_ids: &[Uuid],
    ) -> Result<(), Error>;
    async fn record_screening(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        verdict: &ScreeningVerdict,
    ) -> Result<bool, Error>;
    async fn set_price(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        nightly_cents: i64,
    ) -> Result<(), Error>;
    async fn set_minimum_nights(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        nights: i64,
    ) -> Result<(), Error>;
    async fn set_booking_url(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        booking_url: &str,
    ) -> Result<(), Error>;
    async fn set_words(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        title: &str,
        description: &str,
    ) -> Result<(), Error>;
    async fn set_rules(
        &self,
        user_id: Uuid,
        listing_id: Uuid,
        rules: &[HouseRule],
    ) -> Result<(), Error>;
}

#[async_trait]
pub trait PhotoSigner: Send + Sync {
    async fn presign_download(&self, key: &str, expires: Duration) -> Result<String, BoxError>;
}

#[async_trait]
pub trait PhotoFileReader: Send + Sync {
    async fn read(&self, key: &str, max_bytes: u64) -> Result<Vec<u8>, BoxError>;
}

#[async_trait]
pub trait PhotoFileWriter: Send + Sync {
    async fn write(&self, key: &str, content_type: &str, data: Vec<u8>) -> Result<(), BoxError>;
    async fn remove(&self, key: &str) -> Result<(), BoxError>;
}

#[async_trait]
pub trait PhotoObjects: PhotoSigner + PhotoFileReader + PhotoFileWriter {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> Result<String, BoxError>;
    async fn stat(&self, key: &str) -> Result<ObjectInfo, BoxError>;
}

pub trait CardBackfillFiles: PhotoFileReader + PhotoFileWriter {}

impl<T: PhotoFileReader + PhotoFileWriter + ?Sized> CardBackfillFiles for T {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PhotoVerdict {
    Passed,
    Refused(PhotoRefusal),
    Unsure(PhotoRefusal),
}

#[async_trait]
pub trait PhotoScreener: Send + Sync {
    async fn screen(&self, photo: &[u8], content_type: &str) -> Result<PhotoVerdict, BoxError>;
}

#[async_trait]
pub trait BackgroundRunner: Send + Sync {
    async fn run(&self, work: BoxFuture<'static, ()>);
}

#[async_trait]
pub trait PublishedListingReader: Send + Sync {
    async fn list_published(&self) -> Result<Vec<PublicListing>, Error>;
    async fn get_published(&self, id: Uuid) -> Result<PublicListing, Error>;
}

#[async_trait]
pub trait HostListingReader: Send + Sync {
    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<HostListing>, Error>;
}

#[async_trait]
pub trait FeaturedReader: Send + Sync {
    async fn list_featured(&self, min_tier: i64, limit: i64) -> Result<Vec<PublicListing>, Error>;
}

#[async_trait]
pub trait PublishedListingSearcher: Send + Sync {
    async fn search_published(&self, filter: &SearchFilter) -> Result<SearchResult, Error>;
}

#[async_trait]
pub trait ListingSearcher: Send + Sync {
    async fn search(&self, filter: &SearchFilter) -> Result<SearchResult, Error>;
}

#[async_trait]
pub trait CardBackfillStore: Send + Sync {
    async fn published_photos(&self) -> Result<Vec<PhotoToResize>, Error>;
    async fn replace_photo_key(&self, photo: &PhotoToResize, new_key: &str) -> Result<bool, Error>;
}

#[async_trait]
pub trait ListingPurgeStore: Send + Sync {
    async fn purge_archived(&self, grace_days: i64, batch: i64) -> Result<i64, Error>;
}

#[async_trait]
pub trait ListingCreator: Send + Sync {
    async fn create_listing(
        &self,
        host_id: Uuid,
        input: CreateListingInput,
    ) -> Result<Listing, Error>;

    fn deleter(&self) -> Option<&dyn ListingDeleter> {
        None
    }
}

#[async_trait]
pub trait ListingDeleter: Send + Sync {
    async fn delete_listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait ListingPublisher: Send + Sync {
    async fn publish_listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait MediaManager: Send + Sync {
    async fn setup(&self, host_id: Uuid, listing_id: Uuid) -> Result<Setup, Error>;
    async fn request_photo_upload(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<PhotoTicket, Error>;
    async fn add_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        key: &str,
        alt_text: &str,
    ) -> Result<Setup, Error>;
    async fn remove_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo_id: Uuid,
    ) -> Result<Setup, Error>;
    async fn reorder_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo_ids: &[Uuid],
    ) -> Result<Setup, Error>;
    async fn set_price(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nightly_cents: i64,
    ) -> Result<Setup, Error>;
    async fn set_words(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        title: &str,
        description: &str,
    ) -> Result<Setup, Error>;
    async fn set_rules(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        rules: Vec<HouseRule>,
    ) -> Result<Setup, Error>;
    async fn set_minimum_nights(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nights: i64,
    ) -> Result<Setup, Error>;
    async fn set_booking_url(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        booking_url: &str,
    ) -> Result<Setup, Error>;
}

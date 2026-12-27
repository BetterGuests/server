use std::collections::HashSet;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures_util::future::{BoxFuture, join_all, try_join_all};
use regex::Regex;
use uuid::Uuid;

use super::booking_link::booking_link;
use super::fingerprint::fingerprint_of;
use super::house_rules::{HOUSE_RULE_OPTIONS, validate_rules};
use super::photo::bounded_card_version_of;
use super::public::PHOTO_URL_LIFETIME;
use super::sync::PlacedPhoto;
use super::{
    Address, Amenity, BackgroundRunner, CreateListingInput, Error, HostCards, HostPms,
    HostVerifier, HouseRule, Listing, ListingCreator, ListingDeleter, ListingPhoto,
    ListingPublishStore, ListingPublisher, ListingStatus, ListingStore, ListingType, MediaManager,
    MediaStore, PhotoFileWriter, PhotoFingerprint, PhotoObjects, PhotoRefusal, PhotoScreener,
    PhotoScreening, PhotoTicket, PhotoVerdict, PropertyType, ScreeningVerdict, Setup,
    TimeZoneFinder,
};
use crate::{contact_info, photo_clean, stays};

pub(super) const MAX_PHOTO_BYTES: u64 = 10 << 20;
pub(super) const MAX_PHOTOS: usize = 20;
pub(super) const MIN_PUBLISH_PHOTOS: i64 = 5;
const MAX_ALT_TEXT_LENGTH: usize = 500;
pub(super) const MIN_NIGHTLY_CENTS: i64 = 100;
pub(super) const MAX_NIGHTLY_CENTS: i64 = 10_000_000;
const PHOTO_UPLOAD_LIFETIME: Duration = Duration::from_secs(10 * 60);
pub(super) const MAX_SCREENED_PHOTO_BYTES: u64 = 7 * 1024 * 1024;
const PUBLISH_SCREENING_WAIT: Duration = Duration::from_secs(20);
const BACKGROUND_SCREENING_DEADLINE: Duration = Duration::from_secs(10 * 60);
pub(super) const SIZED_PHOTO_SUFFIX: &str = ".sized.jpg";
const CARD_PHOTO_SUFFIX: &str = ".card.jpg";

static UPLOAD_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f-]{36}\.(jpg|png|webp)$").ok());
static STORED_NAME: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f-]{36}(\.sized\.jpg|\.(jpg|png|webp))$").ok());

fn extension_for(content_type: &str) -> Option<&'static str> {
    match content_type {
        "image/jpeg" => Some(".jpg"),
        "image/png" => Some(".png"),
        "image/webp" => Some(".webp"),
        _ => None,
    }
}

fn detect_content_type(data: &[u8]) -> &'static str {
    if data.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if data.starts_with(b"RIFF") && data.get(8..14) == Some(b"WEBPVP".as_slice()) {
        "image/webp"
    } else {
        "application/octet-stream"
    }
}

pub(super) fn photo_key_prefix(listing_id: Uuid) -> String {
    format!("listings/{listing_id}/")
}

fn owned_name_matches(key: &str, listing_id: Uuid, pattern: &Option<Regex>) -> bool {
    key.strip_prefix(&photo_key_prefix(listing_id))
        .is_some_and(|name| {
            pattern
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(name))
        })
}

pub(super) fn valid_photo_key(key: &str, listing_id: Uuid) -> bool {
    owned_name_matches(key, listing_id, &STORED_NAME)
}

fn valid_upload_key(key: &str, listing_id: Uuid) -> bool {
    owned_name_matches(key, listing_id, &UPLOAD_NAME)
}

pub(super) fn server_photo_base(listing_id: Uuid, upload_key: &str) -> String {
    format!(
        "{}{}",
        photo_key_prefix(listing_id),
        Uuid::new_v5(&listing_id, upload_key.as_bytes())
    )
}

pub(super) fn card_key_of(stored_key: &str) -> Option<String> {
    stored_key
        .strip_suffix(SIZED_PHOTO_SUFFIX)
        .map(|base| format!("{base}{CARD_PHOTO_SUFFIX}"))
}

pub(super) async fn write_sized_photo<F: PhotoFileWriter + ?Sized>(
    files: &F,
    sized_key: &str,
    original: Vec<u8>,
    card: Vec<u8>,
) -> Result<(), Error> {
    let card_key = card_key_of(sized_key).unwrap_or_default();
    files
        .write(&card_key, "image/jpeg", card)
        .await
        .map_err(|error| Error::context("store card photo", error))?;
    if let Err(error) = files.write(sized_key, "image/jpeg", original).await {
        remove_photo_files(files, &[&card_key]).await;
        return Err(Error::context("store sized photo", error));
    }
    Ok(())
}

pub(super) async fn remove_photo_files<F: PhotoFileWriter + ?Sized>(files: &F, keys: &[&str]) {
    for key in keys {
        if let Err(error) = files.remove(key).await {
            tracing::warn!(%error, "Remove listing photo");
        }
    }
}

struct SpawnedWork;

#[async_trait]
impl BackgroundRunner for SpawnedWork {
    async fn run(&self, work: BoxFuture<'static, ()>) {
        tokio::spawn(work);
    }
}

#[derive(Clone)]
pub struct ListingService {
    pub(super) store: Arc<dyn ListingStore>,
    publish_store: Option<Arc<dyn ListingPublishStore>>,
    verifier: Option<Arc<dyn HostVerifier>>,
    host_verification_required: bool,
    property_systems: Option<Arc<dyn HostPms>>,
    cards: Option<Arc<dyn HostCards>>,
    media: Option<Arc<dyn MediaStore>>,
    objects: Option<Arc<dyn PhotoObjects>>,
    screener: Option<Arc<dyn PhotoScreener>>,
    time_zones: Option<Arc<dyn TimeZoneFinder>>,
    pub(super) background: Arc<dyn BackgroundRunner>,
    pub(super) now: Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>,
    pub(super) new_id: Arc<dyn Fn() -> Uuid + Send + Sync>,
}

impl ListingService {
    pub fn new(store: Arc<dyn ListingStore>) -> Self {
        Self {
            store,
            publish_store: None,
            verifier: None,
            host_verification_required: true,
            property_systems: None,
            cards: None,
            media: None,
            objects: None,
            screener: None,
            time_zones: None,
            background: Arc::new(SpawnedWork),
            now: Arc::new(Utc::now),
            new_id: Arc::new(Uuid::new_v4),
        }
    }

    pub fn with_time_zones(mut self, finder: Arc<dyn TimeZoneFinder>) -> Self {
        self.time_zones = Some(finder);
        self
    }

    pub fn with_property_system_requirement(mut self, systems: Arc<dyn HostPms>) -> Self {
        self.property_systems = Some(systems);
        self
    }

    pub fn with_card_requirement(mut self, cards: Arc<dyn HostCards>) -> Self {
        self.cards = Some(cards);
        self
    }

    pub fn with_publishing(
        mut self,
        store: Arc<dyn ListingPublishStore>,
        verifier: Arc<dyn HostVerifier>,
    ) -> Self {
        self.publish_store = Some(store);
        self.verifier = Some(verifier);
        self
    }

    pub fn with_host_verification_required(mut self, required: bool) -> Self {
        self.host_verification_required = required;
        self
    }

    pub fn with_screening(mut self, screener: Arc<dyn PhotoScreener>) -> Self {
        self.screener = Some(screener);
        self
    }

    pub fn with_media(
        mut self,
        store: Arc<dyn MediaStore>,
        objects: Option<Arc<dyn PhotoObjects>>,
    ) -> Self {
        self.media = Some(store);
        self.objects = objects;
        self
    }

    pub(super) fn media(&self) -> Result<&dyn MediaStore, Error> {
        self.media.as_deref().ok_or(Error::UploadsDisabled)
    }

    fn objects(&self) -> Result<&dyn PhotoObjects, Error> {
        self.objects.as_deref().ok_or(Error::UploadsDisabled)
    }

    fn time_zone_for(&self, address: &Address) -> String {
        self.time_zones
            .as_ref()
            .and_then(|finder| finder.zone_at(address.latitude, address.longitude))
            .unwrap_or_else(|| stays::DEFAULT_TIME_ZONE.to_owned())
    }

    async fn require_property_system(&self, host_id: Uuid) -> Result<(), Error> {
        let Some(systems) = &self.property_systems else {
            return Ok(());
        };
        let connected = systems
            .connected(host_id)
            .await
            .map_err(|error| Error::context("check property system", error))?;
        if !connected {
            return Err(Error::PropertySystemRequired);
        }
        Ok(())
    }

    async fn require_card(&self, host_id: Uuid) -> Result<(), Error> {
        let Some(cards) = &self.cards else {
            return Ok(());
        };
        let saved = cards
            .has_card(host_id)
            .await
            .map_err(|error| Error::context("check host card", error))?;
        if !saved {
            return Err(Error::CardRequired);
        }
        Ok(())
    }

    async fn require_working_card(&self, host_id: Uuid) -> Result<(), Error> {
        self.require_card(host_id).await?;
        let Some(cards) = &self.cards else {
            return Ok(());
        };
        let on_hold = cards
            .on_hold(host_id)
            .await
            .map_err(|error| Error::context("check host card hold", error))?;
        if on_hold {
            return Err(Error::CardDeclined);
        }
        Ok(())
    }

    async fn create_by_hand(
        &self,
        host_id: Uuid,
        input: CreateListingInput,
    ) -> Result<Listing, Error> {
        self.require_property_system(host_id).await?;
        self.require_card(host_id).await?;
        self.create_listing(host_id, input).await
    }

    pub async fn create_listing(
        &self,
        host_id: Uuid,
        input: CreateListingInput,
    ) -> Result<Listing, Error> {
        let input = validate_create_input(input)?;
        let now = (self.now)();
        let listing = Listing {
            id: (self.new_id)(),
            host_id,
            time_zone: self.time_zone_for(&input.address),
            title: input.title,
            description: input.description,
            address: input.address,
            listing_type: input.listing_type,
            property_type: input.property_type,
            max_guests: input.max_guests,
            minimum_age_to_book: input.minimum_age_to_book,
            bedrooms: input.bedrooms,
            beds: input.beds,
            bathrooms: input.bathrooms,
            amenities: input.amenities,
            photos: Vec::new(),
            rules: input.rules,
            status: ListingStatus::DRAFT,
            created_at: now,
            updated_at: now,
            review_count: 0,
            reviews: Vec::new(),
        };
        self.store.create(host_id, &listing).await?;
        Ok(listing)
    }

    pub async fn publish_listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let Some(publish_store) = &self.publish_store else {
            return Err(Error::VerificationRequired);
        };
        if self.host_verification_required {
            let Some(verifier) = &self.verifier else {
                return Err(Error::VerificationRequired);
            };
            let verified = verifier
                .current_verification_id(host_id)
                .await
                .map_err(|error| Error::context("check host verification", error))?;
            if verified.is_none() {
                return Err(Error::VerificationRequired);
            }
        }
        self.require_property_system(host_id).await?;
        self.require_working_card(host_id).await?;
        self.screen_pending_photos(host_id, listing_id).await?;
        publish_store.publish(host_id, listing_id).await
    }

    pub async fn setup(&self, host_id: Uuid, listing_id: Uuid) -> Result<Setup, Error> {
        let mut setup = self.media()?.setup(host_id, listing_id).await?;
        setup.rule_options = HOUSE_RULE_OPTIONS;
        let Some(objects) = &self.objects else {
            return Ok(setup);
        };
        for photo in &mut setup.photos {
            photo.url = objects
                .presign_download(&photo.object_key, PHOTO_URL_LIFETIME)
                .await
                .map_err(|error| Error::context("sign listing photo", error))?;
        }
        Ok(setup)
    }

    pub async fn request_photo_upload(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<PhotoTicket, Error> {
        let objects = self.objects()?;
        let extension = extension_for(content_type)
            .filter(|_| size_bytes > 0 && size_bytes <= MAX_PHOTO_BYTES as i64)
            .ok_or(Error::PhotoRejected)?;
        let setup = self.media()?.setup(host_id, listing_id).await?;
        if setup.photos.len() >= MAX_PHOTOS {
            return Err(Error::TooManyPhotos);
        }
        let key = format!(
            "{}{}{extension}",
            photo_key_prefix(listing_id),
            (self.new_id)()
        );
        let upload_url = objects
            .presign_upload(&key, content_type, size_bytes, PHOTO_UPLOAD_LIFETIME)
            .await
            .map_err(|error| Error::context("presign listing photo", error))?;
        Ok(PhotoTicket {
            upload_url,
            photo_key: key,
            content_type: content_type.to_owned(),
            expires_in: PHOTO_UPLOAD_LIFETIME.as_secs() as i64,
            max_bytes: MAX_PHOTO_BYTES as i64,
        })
    }

    pub async fn add_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        key: &str,
        alt_text: &str,
    ) -> Result<Setup, Error> {
        match self
            .place_photo(host_id, listing_id, key, alt_text, MAX_PHOTOS)
            .await?
        {
            PlacedPhoto::Added(_) => self.setup(host_id, listing_id).await,
            PlacedPhoto::AlreadyThere(_) => Err(Error::DuplicatePhoto),
        }
    }

    pub(super) async fn place_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        key: &str,
        alt_text: &str,
        most: usize,
    ) -> Result<PlacedPhoto, Error> {
        let objects = self.objects()?;
        if !valid_upload_key(key, listing_id) {
            return Err(Error::InvalidPhotoKey);
        }
        let alt_text = alt_text.trim();
        if alt_text.len() > MAX_ALT_TEXT_LENGTH {
            return Err(Error::InvalidListing(format!(
                "photo description must be {MAX_ALT_TEXT_LENGTH} characters or fewer"
            )));
        }
        keep_on_platform(&[alt_text])?;
        let current = self.media()?.setup(host_id, listing_id).await?;
        let resized_key = server_photo_base(listing_id, key) + SIZED_PHOTO_SUFFIX;
        if current
            .photos
            .iter()
            .any(|photo| photo.object_key == key || photo.object_key == resized_key)
        {
            return Err(Error::PhotoAlreadyAdded);
        }
        if current.photos.len() >= most {
            return Err(Error::TooManyPhotos);
        }
        let info = objects
            .stat(key)
            .await
            .map_err(|_| Error::PhotoNotUploaded)?;
        if extension_for(&info.content_type).is_none()
            || info.size <= 0
            || info.size > MAX_PHOTO_BYTES as i64
        {
            self.discard(key).await;
            return Err(Error::PhotoRejected);
        }
        if self.screener.is_some() && info.size > MAX_SCREENED_PHOTO_BYTES as i64 {
            self.discard(key).await;
            return Err(Error::PhotoTooLargeToCheck);
        }
        let mut data = objects
            .read(key, MAX_PHOTO_BYTES)
            .await
            .map_err(|error| check_failed("read upload", error))?;
        let Ok(cleaned) = clean(data.clone()).await else {
            self.discard(key).await;
            return Err(Error::PhotoRejected);
        };
        if cleaned != data {
            objects
                .write(key, &info.content_type, cleaned.clone())
                .await
                .map_err(|error| check_failed("store cleaned photo", error))?;
            data = cleaned;
        }
        let fingerprint = fingerprint(data.clone()).await;
        if let Some(twin) = self.already_listed(fingerprint, &current.photos).await {
            self.discard(key).await;
            return Ok(PlacedPhoto::AlreadyThere(twin));
        }
        let mut photo = ListingPhoto {
            id: (self.new_id)(),
            object_key: key.to_owned(),
            alt_text: alt_text.to_owned(),
            screening: PhotoScreening::PASSED,
            fingerprint,
            ..ListingPhoto::default()
        };
        if self.screener.is_some() {
            photo.screening = PhotoScreening::PENDING;
        } else {
            match self.store_resized(listing_id, key, data).await {
                Err(error) => tracing::warn!(%error, "Resize listing photo"),
                Ok(Some(sized_key)) => photo.object_key = sized_key,
                Ok(None) => {}
            }
        }
        let photo_id = photo.id;
        let stored = if most == MAX_PHOTOS {
            self.media()?.add_photo(host_id, listing_id, &photo).await
        } else {
            self.syncing()?
                .add_synced_photo(host_id, listing_id, &photo, most)
                .await
        };
        if let Err(error) = stored {
            if photo.object_key != key {
                self.discard_unless_listed(host_id, listing_id, &photo.object_key)
                    .await;
            }
            if matches!(error, Error::DuplicatePhoto) {
                self.discard(key).await;
            }
            return Err(error);
        }
        if photo.object_key != key {
            self.discard(key).await;
        }
        if photo.screening == PhotoScreening::PENDING {
            let service = self.clone();
            self.background
                .run(Box::pin(async move {
                    let screened = tokio::time::timeout(
                        BACKGROUND_SCREENING_DEADLINE,
                        service.screen_photo(host_id, listing_id, &photo),
                    )
                    .await;
                    match screened {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(%error, "background listing photo screening");
                        }
                        Err(error) => {
                            tracing::warn!(%error, "background listing photo screening");
                        }
                    }
                }))
                .await;
        }
        Ok(PlacedPhoto::Added(photo_id))
    }

    pub async fn import_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        data: Vec<u8>,
    ) -> Result<(), Error> {
        match self
            .store_copy(host_id, listing_id, content_type, data, MAX_PHOTOS)
            .await?
        {
            PlacedPhoto::Added(_) => Ok(()),
            PlacedPhoto::AlreadyThere(_) => Err(Error::DuplicatePhoto),
        }
    }

    pub(super) async fn store_copy(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        data: Vec<u8>,
        most: usize,
    ) -> Result<PlacedPhoto, Error> {
        let objects = self.objects()?;
        let extension = extension_for(content_type)
            .filter(|_| !data.is_empty() && data.len() as u64 <= MAX_PHOTO_BYTES)
            .ok_or(Error::PhotoRejected)?;
        self.media()?.setup(host_id, listing_id).await?;
        let key = format!(
            "{}{}{extension}",
            photo_key_prefix(listing_id),
            (self.new_id)()
        );
        objects
            .write(&key, content_type, data)
            .await
            .map_err(|error| Error::context("store imported photo", error))?;
        let placed = self.place_photo(host_id, listing_id, &key, "", most).await;
        if placed.is_err() {
            self.discard(&key).await;
        }
        placed
    }

    pub async fn reorder_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo_ids: &[Uuid],
    ) -> Result<Setup, Error> {
        let media = self.media()?;
        let repeated = photo_ids.iter().collect::<HashSet<_>>().len() != photo_ids.len();
        if photo_ids.is_empty() || photo_ids.len() > MAX_PHOTOS || repeated {
            return Err(Error::PhotoOrderMismatch);
        }
        media.reorder_photos(host_id, listing_id, photo_ids).await?;
        self.setup(host_id, listing_id).await
    }

    pub async fn remove_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo_id: Uuid,
    ) -> Result<Setup, Error> {
        let key = self
            .media()?
            .remove_photo(host_id, listing_id, photo_id)
            .await?;
        if valid_photo_key(&key, listing_id) {
            self.discard(&key).await;
        }
        self.setup(host_id, listing_id).await
    }

    pub async fn set_price(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nightly_cents: i64,
    ) -> Result<Setup, Error> {
        if !(MIN_NIGHTLY_CENTS..=MAX_NIGHTLY_CENTS).contains(&nightly_cents) {
            return Err(Error::InvalidPrice);
        }
        self.media()?
            .set_price(host_id, listing_id, nightly_cents)
            .await?;
        self.setup(host_id, listing_id).await
    }

    pub async fn set_minimum_nights(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nights: i64,
    ) -> Result<Setup, Error> {
        if !(1..=stays::MAX_NIGHTS).contains(&nights) {
            return Err(Error::InvalidMinimumNights);
        }
        self.media()?
            .set_minimum_nights(host_id, listing_id, nights)
            .await?;
        self.setup(host_id, listing_id).await
    }

    pub async fn set_booking_url(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        booking_url: &str,
    ) -> Result<Setup, Error> {
        let link = if booking_url.trim().is_empty() {
            String::new()
        } else {
            booking_link(booking_url).ok_or(Error::InvalidBookingLink)?
        };
        self.media()?
            .set_booking_url(host_id, listing_id, &link)
            .await?;
        self.setup(host_id, listing_id).await
    }

    pub async fn set_words(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        title: &str,
        description: &str,
    ) -> Result<Setup, Error> {
        let (title, description) = (title.trim(), description.trim());
        validate_words(title, description)?;
        keep_on_platform(&[title, description])?;
        self.media()?
            .set_words(host_id, listing_id, title, description)
            .await?;
        self.setup(host_id, listing_id).await
    }

    pub async fn set_rules(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        mut rules: Vec<HouseRule>,
    ) -> Result<Setup, Error> {
        validate_rules(&mut rules)?;
        self.media()?.set_rules(host_id, listing_id, &rules).await?;
        self.setup(host_id, listing_id).await
    }

    pub async fn delete_listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        let remover = self
            .store
            .remover()
            .ok_or_else(|| Error::Other("listing store cannot delete".into()))?;
        match remover.delete_untouched(host_id, listing_id).await {
            Err(kept @ (Error::DeleteHasBookings | Error::DeleteHasMessages)) => {
                match self.store.archiver() {
                    Some(archiver) => archiver.archive(host_id, listing_id).await,
                    None => Err(kept),
                }
            }
            Err(error) => Err(error),
            Ok(keys) => {
                for key in keys.iter().filter(|key| valid_photo_key(key, listing_id)) {
                    self.discard(key).await;
                }
                Ok(())
            }
        }
    }

    pub(super) async fn discard(&self, key: &str) {
        let Some(objects) = &self.objects else {
            return;
        };
        let card_key = card_key_of(key);
        let mut keys = vec![key];
        keys.extend(card_key.as_deref());
        remove_photo_files(objects.as_ref(), &keys).await;
    }

    async fn discard_unless_listed(&self, host_id: Uuid, listing_id: Uuid, key: &str) {
        if key.is_empty() {
            return;
        }
        let Ok(media) = self.media() else {
            return;
        };
        let Ok(setup) = media.setup(host_id, listing_id).await else {
            return;
        };
        if !setup.photos.iter().any(|photo| photo.object_key == key) {
            self.discard(key).await;
        }
    }

    async fn already_listed(
        &self,
        wanted: PhotoFingerprint,
        listed: &[ListingPhoto],
    ) -> Option<Uuid> {
        if wanted == PhotoFingerprint::NONE {
            return None;
        }
        let known = join_all(listed.iter().map(|photo| async {
            if photo.fingerprint != PhotoFingerprint::NONE {
                return photo.fingerprint;
            }
            let Ok(objects) = self.objects() else {
                return PhotoFingerprint::NONE;
            };
            match objects.read(&photo.object_key, MAX_PHOTO_BYTES).await {
                Ok(data) => fingerprint(data).await,
                Err(_) => PhotoFingerprint::NONE,
            }
        }))
        .await;
        known
            .into_iter()
            .zip(listed)
            .find_map(|(other, photo)| wanted.same_image_as(other).then_some(photo.id))
    }

    pub(super) async fn screen_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo: &ListingPhoto,
    ) -> Result<(), Error> {
        let mut verdict = ScreeningVerdict {
            photo_id: photo.id,
            upload_key: photo.object_key.clone(),
            ..ScreeningVerdict::default()
        };
        match self.screened_copy(listing_id, &photo.object_key).await {
            Ok((screened_key, needs_review)) => {
                verdict.screened_key = screened_key;
                verdict.needs_review = needs_review;
            }
            Err(Error::PhotoRejected) => verdict.refusal = Some(PhotoRefusal::NOT_A_PHOTO),
            Err(Error::PhotoNotAllowed(refusal)) => verdict.refusal = Some(refusal),
            Err(error) => return Err(error),
        }
        let recorded = self
            .media()?
            .record_screening(host_id, listing_id, &verdict)
            .await
            .map_err(|error| Error::context("record photo screening", error))?;
        if !recorded {
            self.discard_unless_listed(host_id, listing_id, &verdict.screened_key)
                .await;
            return Ok(());
        }
        if !verdict.screened_key.is_empty() {
            self.discard(&photo.object_key).await;
        }
        Ok(())
    }

    pub(super) async fn screen_pending_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(), Error> {
        let (Some(media), Some(_)) = (&self.media, &self.screener) else {
            return Ok(());
        };
        let setup = media.setup(host_id, listing_id).await?;
        let checks = try_join_all(
            setup
                .photos
                .iter()
                .filter(|photo| photo.screening == PhotoScreening::PENDING)
                .map(|photo| self.screen_photo(host_id, listing_id, photo)),
        );
        tokio::time::timeout(PUBLISH_SCREENING_WAIT, checks)
            .await
            .map_err(|_| Error::PhotosStillChecking)?
            .map_err(|error| Error::PhotoCheckFailed(Box::new(error)))?;
        Ok(())
    }

    async fn screened_copy(&self, listing_id: Uuid, key: &str) -> Result<(String, bool), Error> {
        let objects = self.objects()?;
        let screener = self.screener.as_deref().ok_or(Error::UploadsDisabled)?;
        let data = objects
            .read(key, MAX_SCREENED_PHOTO_BYTES)
            .await
            .map_err(|error| check_failed("read upload", error))?;
        let content_type = detect_content_type(&data);
        let extension = extension_for(content_type).ok_or(Error::PhotoRejected)?;
        let data = clean(data).await.map_err(|_| Error::PhotoRejected)?;
        let verdict = screener
            .screen(&data, content_type)
            .await
            .map_err(Error::PhotoCheckFailed)?;
        let needs_review = match verdict {
            PhotoVerdict::Passed => false,
            PhotoVerdict::Unsure(_) => true,
            PhotoVerdict::Refused(refusal) => return Err(Error::PhotoNotAllowed(refusal)),
        };
        if let Some(sized_key) = self
            .store_resized(listing_id, key, data.clone())
            .await
            .map_err(|error| Error::PhotoCheckFailed(Box::new(error)))?
        {
            return Ok((sized_key, needs_review));
        }
        let screened_key = server_photo_base(listing_id, key) + extension;
        objects
            .write(&screened_key, content_type, data)
            .await
            .map_err(|error| check_failed("store checked photo", error))?;
        Ok((screened_key, needs_review))
    }

    async fn store_resized(
        &self,
        listing_id: Uuid,
        upload_key: &str,
        data: Vec<u8>,
    ) -> Result<Option<String>, Error> {
        let Some(card) = bounded_card_version_of(&data).await else {
            return Ok(None);
        };
        let sized_key = server_photo_base(listing_id, upload_key) + SIZED_PHOTO_SUFFIX;
        write_sized_photo(self.objects()?, &sized_key, data, card).await?;
        Ok(Some(sized_key))
    }
}

fn check_failed(context: &'static str, error: super::BoxError) -> Error {
    Error::PhotoCheckFailed(Box::new(Error::Context(context, error)))
}

async fn clean(data: Vec<u8>) -> Result<Vec<u8>, ()> {
    tokio::task::spawn_blocking(move || photo_clean::clean(&data))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())
}

async fn fingerprint(data: Vec<u8>) -> PhotoFingerprint {
    tokio::task::spawn_blocking(move || fingerprint_of(&data))
        .await
        .unwrap_or_default()
}

pub(super) fn keep_on_platform(shown: &[&str]) -> Result<(), Error> {
    if shown.iter().any(|text| contact_info::found(text)) {
        return Err(Error::ListingContact);
    }
    Ok(())
}

fn invalid(message: &str) -> Error {
    Error::InvalidListing(message.to_owned())
}

fn upper_like_go(text: &str) -> String {
    text.chars()
        .map(|character| {
            let mut upper = character.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(single), None) => single,
                _ => character,
            }
        })
        .collect()
}

fn trimmed(text: &mut String) {
    *text = text.trim().to_owned();
}

fn validate_create_input(mut input: CreateListingInput) -> Result<CreateListingInput, Error> {
    trimmed(&mut input.title);
    trimmed(&mut input.description);
    let address = &mut input.address;
    trimmed(&mut address.line1);
    trimmed(&mut address.line2);
    trimmed(&mut address.city);
    trimmed(&mut address.region);
    trimmed(&mut address.postal_code);
    address.country_code = upper_like_go(address.country_code.trim());

    validate_core_fields(&input)?;
    validate_address(&input.address)?;
    keep_on_platform(&[
        &input.title,
        &input.description,
        &input.address.line1,
        &input.address.line2,
        &input.address.city,
        &input.address.region,
    ])?;
    validate_capacity(&input)?;
    let rule_count = input.rules.as_ref().map_or(0, Vec::len);
    if input.amenities.len() > 100 || rule_count > HOUSE_RULE_OPTIONS.len() {
        return Err(invalid("too many amenities or rules"));
    }
    input.amenities = dedupe_amenities(&input.amenities)?;
    if !input.photos.is_empty() {
        return Err(invalid("photos are added after the draft is created"));
    }
    if let Some(rules) = &mut input.rules {
        validate_rules(rules)?;
    }
    Ok(input)
}

fn validate_core_fields(input: &CreateListingInput) -> Result<(), Error> {
    validate_words(&input.title, &input.description)?;
    if !is_listing_type(&input.listing_type) || !is_property_type(&input.property_type) {
        return Err(invalid("unsupported listing or property type"));
    }
    Ok(())
}

pub(super) fn validate_words(title: &str, description: &str) -> Result<(), Error> {
    if !(4..=120).contains(&title.len()) {
        return Err(invalid("title must be 4-120 characters"));
    }
    if !(20..=5000).contains(&description.len()) {
        return Err(invalid("description must be 20-5000 characters"));
    }
    Ok(())
}

fn validate_address(address: &Address) -> Result<(), Error> {
    if address.line1.is_empty() || address.city.is_empty() || address.country_code.len() != 2 {
        return Err(invalid(
            "line1, city, and a two-letter country_code are required",
        ));
    }
    if address.latitude < -90.0
        || address.latitude > 90.0
        || address.longitude < -180.0
        || address.longitude > 180.0
    {
        return Err(invalid("latitude or longitude is out of range"));
    }
    Ok(())
}

fn validate_capacity(input: &CreateListingInput) -> Result<(), Error> {
    validate_guests(input.max_guests)?;
    if !(18..=99).contains(&input.minimum_age_to_book) {
        return Err(invalid("minimum_age_to_book must be between 18 and 99"));
    }
    validate_rooms(input.bedrooms, input.beds, input.bathrooms)
}

pub(super) fn validate_guests(max_guests: i64) -> Result<(), Error> {
    if !(1..=50).contains(&max_guests) {
        return Err(invalid("max_guests must be between 1 and 50"));
    }
    Ok(())
}

pub(super) fn validate_rooms(bedrooms: i64, beds: i64, bathrooms: f64) -> Result<(), Error> {
    if !(0..=50).contains(&bedrooms)
        || !(1..=100).contains(&beds)
        || !(0.5..=50.0).contains(&bathrooms)
    {
        return Err(invalid("bedroom, bed, or bathroom count is out of range"));
    }
    Ok(())
}

fn quoted(text: &str) -> String {
    let mut quoted = String::from('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\x07' => quoted.push_str("\\a"),
            '\x08' => quoted.push_str("\\b"),
            '\x0c' => quoted.push_str("\\f"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            '\x0b' => quoted.push_str("\\v"),
            other if other == ' ' || other.escape_debug().len() == 1 => quoted.push(other),
            other if u32::from(other) < 0x80 => {
                quoted.push_str(&format!("\\x{:02x}", u32::from(other)));
            }
            other if u32::from(other) <= 0xffff => {
                quoted.push_str(&format!("\\u{:04x}", u32::from(other)));
            }
            other => quoted.push_str(&format!("\\U{:08x}", u32::from(other))),
        }
    }
    quoted.push('"');
    quoted
}

fn dedupe_amenities(input: &[Amenity]) -> Result<Vec<Amenity>, Error> {
    let mut seen = HashSet::new();
    let mut amenities = Vec::with_capacity(input.len());
    for amenity in input {
        if !Amenity::CURRENT.contains(amenity) {
            return Err(Error::InvalidListing(format!(
                "unknown amenity {}",
                quoted(amenity.as_str())
            )));
        }
        if seen.insert(amenity) {
            amenities.push(amenity.clone());
        }
    }
    Ok(amenities)
}

fn is_listing_type(value: &ListingType) -> bool {
    [
        ListingType::ENTIRE_PLACE,
        ListingType::PRIVATE_ROOM,
        ListingType::SHARED_ROOM,
    ]
    .contains(value)
}

pub fn is_property_type(value: &PropertyType) -> bool {
    [
        PropertyType::HOUSE,
        PropertyType::APARTMENT,
        PropertyType::CONDO,
        PropertyType::TOWNHOUSE,
        PropertyType::VILLA,
        PropertyType::CABIN,
        PropertyType::COTTAGE,
        PropertyType::UNIQUE,
    ]
    .contains(value)
}

#[async_trait]
impl ListingCreator for ListingService {
    async fn create_listing(
        &self,
        host_id: Uuid,
        input: CreateListingInput,
    ) -> Result<Listing, Error> {
        self.create_by_hand(host_id, input).await
    }

    fn deleter(&self) -> Option<&dyn ListingDeleter> {
        Some(self)
    }
}

#[async_trait]
impl ListingDeleter for ListingService {
    async fn delete_listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        ListingService::delete_listing(self, host_id, listing_id).await
    }
}

#[async_trait]
impl ListingPublisher for ListingService {
    async fn publish_listing(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        ListingService::publish_listing(self, host_id, listing_id).await
    }
}

#[async_trait]
impl MediaManager for ListingService {
    async fn setup(&self, host_id: Uuid, listing_id: Uuid) -> Result<Setup, Error> {
        ListingService::setup(self, host_id, listing_id).await
    }

    async fn request_photo_upload(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<PhotoTicket, Error> {
        ListingService::request_photo_upload(self, host_id, listing_id, content_type, size_bytes)
            .await
    }

    async fn add_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        key: &str,
        alt_text: &str,
    ) -> Result<Setup, Error> {
        ListingService::add_photo(self, host_id, listing_id, key, alt_text).await
    }

    async fn remove_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo_id: Uuid,
    ) -> Result<Setup, Error> {
        ListingService::remove_photo(self, host_id, listing_id, photo_id).await
    }

    async fn reorder_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo_ids: &[Uuid],
    ) -> Result<Setup, Error> {
        ListingService::reorder_photos(self, host_id, listing_id, photo_ids).await
    }

    async fn set_price(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nightly_cents: i64,
    ) -> Result<Setup, Error> {
        ListingService::set_price(self, host_id, listing_id, nightly_cents).await
    }

    async fn set_words(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        title: &str,
        description: &str,
    ) -> Result<Setup, Error> {
        ListingService::set_words(self, host_id, listing_id, title, description).await
    }

    async fn set_rules(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        rules: Vec<HouseRule>,
    ) -> Result<Setup, Error> {
        ListingService::set_rules(self, host_id, listing_id, rules).await
    }

    async fn set_minimum_nights(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        nights: i64,
    ) -> Result<Setup, Error> {
        ListingService::set_minimum_nights(self, host_id, listing_id, nights).await
    }

    async fn set_booking_url(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        booking_url: &str,
    ) -> Result<Setup, Error> {
        ListingService::set_booking_url(self, host_id, listing_id, booking_url).await
    }
}

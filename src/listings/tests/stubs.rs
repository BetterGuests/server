use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use jpeg_encoder::{ColorType, Encoder, SamplingFactor};
use uuid::Uuid;

use super::super::service::photo_key_prefix;
use super::super::*;

pub fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().expect("test lock")
}

pub fn jpeg_from(pixels: &[u8], width: usize, height: usize, quality: u8) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut encoder = Encoder::new(&mut encoded, quality);
    encoder.set_sampling_factor(SamplingFactor::F_2_2);
    encoder
        .encode(pixels, width as u16, height as u16, ColorType::Rgb)
        .expect("encode test photo");
    encoded
}

pub fn picture(width: usize, height: usize) -> Vec<u8> {
    (0..height)
        .flat_map(|y| (0..width).flat_map(move |x| [(x * 7) as u8, (y * 5) as u8, (x + y) as u8]))
        .collect()
}

pub fn jpeg_of(width: usize, height: usize) -> Vec<u8> {
    jpeg_from(&picture(width, height), width, height, 95)
}

pub fn tiny_jpeg() -> Vec<u8> {
    jpeg_from(&[0; 8 * 6 * 3], 8, 6, 75)
}

pub fn own_key(listing_id: Uuid) -> String {
    format!("{}{}.jpg", photo_key_prefix(listing_id), Uuid::new_v4())
}

#[derive(Default)]
pub struct MediaState {
    pub minimum_nights: i64,
    pub booking_url: String,
    pub setup: Setup,
    pub added: Vec<ListingPhoto>,
    pub price: i64,
    pub removed: String,
    pub racing_photos: Vec<ListingPhoto>,
}

pub struct MediaStoreStub {
    pub owner: Uuid,
    pub state: Mutex<MediaState>,
}

impl MediaStoreStub {
    pub fn new(owner: Uuid) -> Arc<Self> {
        Arc::new(Self {
            owner,
            state: Mutex::new(MediaState {
                setup: Setup {
                    status: ListingStatus::DRAFT,
                    ..Setup::default()
                },
                ..MediaState::default()
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, MediaState> {
        lock(&self.state)
    }

    pub fn photos(&self) -> Vec<ListingPhoto> {
        self.state().setup.photos.clone()
    }

    pub fn only_photo(&self) -> ListingPhoto {
        let photos = self.photos();
        assert_eq!(photos.len(), 1, "{photos:?}");
        photos[0].clone()
    }
}

#[async_trait]
impl MediaStore for MediaStoreStub {
    async fn setup(&self, user_id: Uuid, _: Uuid) -> Result<Setup, Error> {
        if user_id != self.owner {
            return Err(Error::NotListingOwner);
        }
        Ok(self.state().setup.clone())
    }

    async fn add_photo(&self, _: Uuid, _: Uuid, photo: &ListingPhoto) -> Result<(), Error> {
        let mut state = self.state();
        if state
            .setup
            .photos
            .iter()
            .chain(&state.racing_photos)
            .any(|listed| photo.fingerprint.same_image_as(listed.fingerprint))
        {
            return Err(Error::DuplicatePhoto);
        }
        state.added.push(photo.clone());
        state.setup.photos.push(photo.clone());
        Ok(())
    }

    async fn remove_photo(&self, _: Uuid, _: Uuid, _: Uuid) -> Result<String, Error> {
        Ok(self.state().removed.clone())
    }

    async fn reorder_photos(&self, _: Uuid, _: Uuid, photo_ids: &[Uuid]) -> Result<(), Error> {
        let mut state = self.state();
        if photo_ids.len() != state.setup.photos.len() {
            return Err(Error::PhotoOrderMismatch);
        }
        let reordered = photo_ids
            .iter()
            .map(|id| state.setup.photos.iter().find(|photo| photo.id == *id))
            .map(|photo| photo.cloned().ok_or(Error::PhotoOrderMismatch))
            .collect::<Result<Vec<_>, _>>()?;
        state.setup.photos = reordered;
        Ok(())
    }

    async fn record_screening(
        &self,
        _: Uuid,
        _: Uuid,
        verdict: &ScreeningVerdict,
    ) -> Result<bool, Error> {
        let mut state = self.state();
        let waiting = state.setup.photos.iter_mut().find(|photo| {
            photo.id == verdict.photo_id
                && photo.object_key == verdict.upload_key
                && photo.screening == PhotoScreening::PENDING
        });
        let Some(photo) = waiting else {
            return Ok(false);
        };
        match &verdict.refusal {
            Some(refusal) => {
                photo.screening = PhotoScreening::REFUSED;
                photo.refusal = Some(refusal.clone());
            }
            None => {
                photo.screening = if verdict.needs_review {
                    PhotoScreening::REVIEW
                } else {
                    PhotoScreening::PASSED
                };
                photo.object_key = verdict.screened_key.clone();
            }
        }
        Ok(true)
    }

    async fn set_price(&self, _: Uuid, _: Uuid, nightly_cents: i64) -> Result<(), Error> {
        self.state().price = nightly_cents;
        Ok(())
    }

    async fn set_minimum_nights(&self, _: Uuid, _: Uuid, nights: i64) -> Result<(), Error> {
        self.state().minimum_nights = nights;
        Ok(())
    }

    async fn set_booking_url(&self, _: Uuid, _: Uuid, booking_url: &str) -> Result<(), Error> {
        self.state().booking_url = booking_url.to_owned();
        Ok(())
    }

    async fn set_words(
        &self,
        _: Uuid,
        _: Uuid,
        title: &str,
        description: &str,
    ) -> Result<(), Error> {
        let mut state = self.state();
        state.setup.title = title.to_owned();
        state.setup.description = description.to_owned();
        Ok(())
    }

    async fn set_rules(&self, _: Uuid, _: Uuid, rules: &[HouseRule]) -> Result<(), Error> {
        self.state().setup.rules = rules.to_vec();
        Ok(())
    }
}

#[derive(Default)]
pub struct ObjectState {
    pub info: ObjectInfo,
    pub missing: bool,
    pub deleted: Vec<String>,
    pub content: Vec<u8>,
    pub written: BTreeMap<String, Vec<u8>>,
}

#[derive(Default)]
pub struct PhotoObjectsStub {
    pub state: Mutex<ObjectState>,
}

impl PhotoObjectsStub {
    pub fn holding(content: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(ObjectState {
                info: ObjectInfo {
                    size: 2048,
                    content_type: "image/jpeg".to_owned(),
                },
                content,
                ..ObjectState::default()
            }),
        })
    }

    pub fn state(&self) -> MutexGuard<'_, ObjectState> {
        lock(&self.state)
    }

    pub fn deleted(&self) -> Vec<String> {
        self.state().deleted.clone()
    }

    pub fn written(&self) -> BTreeMap<String, Vec<u8>> {
        self.state().written.clone()
    }

    pub fn set_content(&self, content: Vec<u8>) {
        self.state().content = content;
    }
}

#[async_trait]
impl PhotoSigner for PhotoObjectsStub {
    async fn presign_download(&self, key: &str, _: Duration) -> Result<String, BoxError> {
        Ok(format!("https://storage.test/get/{key}"))
    }
}

#[async_trait]
impl PhotoFileReader for PhotoObjectsStub {
    async fn read(&self, _: &str, _: u64) -> Result<Vec<u8>, BoxError> {
        Ok(self.state().content.clone())
    }
}

#[async_trait]
impl PhotoFileWriter for PhotoObjectsStub {
    async fn write(&self, key: &str, _: &str, data: Vec<u8>) -> Result<(), BoxError> {
        self.state().written.insert(key.to_owned(), data);
        Ok(())
    }

    async fn remove(&self, key: &str) -> Result<(), BoxError> {
        self.state().deleted.push(key.to_owned());
        Ok(())
    }
}

#[async_trait]
impl PhotoObjects for PhotoObjectsStub {
    async fn presign_upload(
        &self,
        key: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> Result<String, BoxError> {
        Ok(format!("https://storage.test/put/{key}"))
    }

    async fn stat(&self, _: &str) -> Result<ObjectInfo, BoxError> {
        let state = self.state();
        if state.missing {
            return Err("missing".into());
        }
        Ok(state.info.clone())
    }
}

pub struct Inline;

#[async_trait]
impl BackgroundRunner for Inline {
    async fn run(&self, work: BoxFuture<'static, ()>) {
        work.await;
    }
}

#[derive(Default)]
pub struct Queued(pub Mutex<Vec<BoxFuture<'static, ()>>>);

#[async_trait]
impl BackgroundRunner for Queued {
    async fn run(&self, work: BoxFuture<'static, ()>) {
        lock(&self.0).push(work);
    }
}

#[derive(Default)]
pub struct ListingStoreStub {
    pub saved: Mutex<Option<(Uuid, Listing)>>,
    pub failure: Option<&'static str>,
}

#[async_trait]
impl ListingStore for ListingStoreStub {
    async fn create(&self, user_id: Uuid, listing: &Listing) -> Result<(), Error> {
        *lock(&self.saved) = Some((user_id, listing.clone()));
        match self.failure {
            Some(failure) => Err(Error::Other(failure.into())),
            None => Ok(()),
        }
    }
}

pub fn service_without_media() -> ListingService {
    ListingService::new(Arc::new(ListingStoreStub::default()))
}

pub struct Harness {
    pub service: ListingService,
    pub store: Arc<MediaStoreStub>,
    pub objects: Arc<PhotoObjectsStub>,
    pub listing_id: Uuid,
}

impl Harness {
    pub fn new() -> Self {
        let store = MediaStoreStub::new(Uuid::new_v4());
        let objects = PhotoObjectsStub::holding(tiny_jpeg());
        let mut service = service_without_media().with_media(store.clone(), Some(objects.clone()));
        service.background = Arc::new(Inline);
        Self {
            service,
            store,
            objects,
            listing_id: Uuid::new_v4(),
        }
    }

    pub fn screened_by(mut self, screener: Arc<dyn PhotoScreener>) -> Self {
        self.service = self.service.with_screening(screener);
        self
    }

    pub fn own_key(&self) -> String {
        own_key(self.listing_id)
    }

    pub async fn add(&self, key: &str, alt_text: &str) -> Result<Setup, Error> {
        self.service
            .add_photo(self.store.owner, self.listing_id, key, alt_text)
            .await
    }
}

#[derive(Default)]
pub struct ScreenerStub {
    pub refusal: Option<PhotoRefusal>,
    pub unsure: bool,
    pub slow: bool,
    pub down: bool,
    pub calls: Mutex<usize>,
}

impl ScreenerStub {
    pub fn calls(&self) -> usize {
        *lock(&self.calls)
    }
}

#[async_trait]
impl PhotoScreener for ScreenerStub {
    async fn screen(&self, _: &[u8], _: &str) -> Result<PhotoVerdict, BoxError> {
        *lock(&self.calls) += 1;
        if self.slow {
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
        if self.down {
            return Err("down".into());
        }
        Ok(match &self.refusal {
            Some(refusal) if self.unsure => PhotoVerdict::Unsure(refusal.clone()),
            Some(refusal) => PhotoVerdict::Refused(refusal.clone()),
            None => PhotoVerdict::Passed,
        })
    }
}

pub fn valid_create_input() -> CreateListingInput {
    CreateListingInput {
        title: "Desert House".to_owned(),
        description: "A quiet and comfortable desert house.".to_owned(),
        address: Address {
            line1: "1 Main St".to_owned(),
            city: "Phoenix".to_owned(),
            country_code: "us".to_owned(),
            latitude: 33.45,
            longitude: -112.07,
            ..Address::default()
        },
        listing_type: ListingType::ENTIRE_PLACE,
        property_type: PropertyType::HOUSE,
        max_guests: 4,
        minimum_age_to_book: 21,
        bedrooms: 2,
        beds: 2,
        bathrooms: 1.5,
        amenities: vec![Amenity::WIFI, Amenity::KITCHEN, Amenity::WIFI],
        photos: Vec::new(),
        rules: Some(vec![HouseRule {
            title: "No smoking indoors".to_owned(),
            description: String::new(),
        }]),
    }
}

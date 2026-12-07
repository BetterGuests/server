use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::Mutex;
use uuid::Uuid;

use super::service::card_key_of;
use super::{
    BoxError, Error, FeaturedReader, ListingSearcher, PhotoSigner, PublicListing,
    PublishedListingReader, PublishedListingSearcher, SearchFilter, SearchResult,
};

pub(super) const MAX_REUSED_PHOTO_LINKS: usize = 10_000;
pub(super) const PHOTO_URL_LIFETIME: Duration = Duration::from_secs(60 * 60);
const PUBLIC_COORDINATE_SCALE: f64 = 100.0;

pub(super) struct ReusedLink {
    url: String,
    reuse_until: Instant,
}

pub struct ReusedPhotoSigner {
    signer: Arc<dyn PhotoSigner>,
    pub(super) links: Mutex<HashMap<(String, Duration), ReusedLink>>,
    pub(super) now: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl ReusedPhotoSigner {
    pub fn new(signer: Arc<dyn PhotoSigner>) -> Self {
        Self {
            signer,
            links: Mutex::new(HashMap::new()),
            now: Box::new(Instant::now),
        }
    }
}

#[async_trait]
impl PhotoSigner for ReusedPhotoSigner {
    async fn presign_download(&self, key: &str, lifetime: Duration) -> Result<String, BoxError> {
        let mut links = self.links.lock().await;
        let wanted = (key.to_owned(), lifetime);
        let now = (self.now)();
        if let Some(link) = links.get(&wanted)
            && now < link.reuse_until
        {
            return Ok(link.url.clone());
        }
        let url = self.signer.presign_download(key, lifetime).await?;
        if links.len() >= MAX_REUSED_PHOTO_LINKS {
            links.retain(|_, link| now < link.reuse_until);
            if links.len() >= MAX_REUSED_PHOTO_LINKS {
                links.clear();
            }
        }
        links.insert(
            wanted,
            ReusedLink {
                url: url.clone(),
                reuse_until: now + lifetime / 2,
            },
        );
        Ok(url)
    }
}

pub struct PublicListingService {
    reader: Arc<dyn PublishedListingReader>,
    signer: Option<Arc<dyn PhotoSigner>>,
    searcher: Option<Arc<dyn PublishedListingSearcher>>,
    pub(super) featured: Option<Arc<dyn FeaturedReader>>,
}

fn round_coordinate(value: f64) -> f64 {
    (value * PUBLIC_COORDINATE_SCALE).round() / PUBLIC_COORDINATE_SCALE
}

impl PublicListingService {
    pub fn new(
        reader: Arc<dyn PublishedListingReader>,
        signer: Option<Arc<dyn PhotoSigner>>,
    ) -> Self {
        Self {
            reader,
            signer,
            searcher: None,
            featured: None,
        }
    }

    pub fn with_searcher(mut self, searcher: Arc<dyn PublishedListingSearcher>) -> Self {
        self.searcher = Some(searcher);
        self
    }

    pub fn with_featured(mut self, featured: Arc<dyn FeaturedReader>) -> Self {
        self.featured = Some(featured);
        self
    }

    pub(super) async fn prepare(&self, listing: &mut PublicListing) -> Result<(), Error> {
        listing.location.latitude = round_coordinate(listing.location.latitude);
        listing.location.longitude = round_coordinate(listing.location.longitude);
        let Some(signer) = &self.signer else {
            return Ok(());
        };
        let listing_id = listing.id;
        let failed = |what: &str, error: BoxError| {
            Error::Other(format!("sign {what} for listing {listing_id}: {error}").into())
        };
        for photo in &mut listing.photos {
            photo.url = signer
                .presign_download(&photo.object_key, PHOTO_URL_LIFETIME)
                .await
                .map_err(|error| failed("photo", error))?;
            let Some(card_key) = card_key_of(&photo.object_key) else {
                continue;
            };
            photo.card_url = signer
                .presign_download(&card_key, PHOTO_URL_LIFETIME)
                .await
                .map_err(|error| failed("card photo", error))?;
        }
        Ok(())
    }

    async fn prepare_all(&self, listings: &mut [PublicListing]) -> Result<(), Error> {
        for listing in listings {
            self.prepare(listing).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl PublishedListingReader for PublicListingService {
    async fn list_published(&self) -> Result<Vec<PublicListing>, Error> {
        let mut listings = self.reader.list_published().await?;
        self.prepare_all(&mut listings).await?;
        Ok(listings)
    }

    async fn get_published(&self, id: Uuid) -> Result<PublicListing, Error> {
        let mut listing = self.reader.get_published(id).await?;
        self.prepare(&mut listing).await?;
        Ok(listing)
    }
}

#[async_trait]
impl ListingSearcher for PublicListingService {
    async fn search(&self, filter: &SearchFilter) -> Result<SearchResult, Error> {
        let searcher = self.searcher.as_ref().ok_or(Error::SearchUnavailable)?;
        let mut result = searcher.search_published(filter).await?;
        self.prepare_all(&mut result.listings).await?;
        Ok(result)
    }
}

#[async_trait]
impl FeaturedReader for PublicListingService {
    async fn list_featured(&self, min_tier: i64, limit: i64) -> Result<Vec<PublicListing>, Error> {
        let Some(featured) = &self.featured else {
            return Ok(Vec::new());
        };
        let mut listings = featured
            .list_featured(min_tier, super::featured::clamp_featured_limit(limit))
            .await?;
        self.prepare_all(&mut listings).await?;
        Ok(listings)
    }
}

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::service::{
    Claim, ImportService, Taken, draft_from, listing_key, street_key, worth_another_try,
};
use super::text::with_scheme;
use super::{
    Credentials, Error, Link, MAX_PHOTOS_PER_LISTING, MAX_PROPERTIES_PER_BATCH, PHOTO_JOB_DEADLINE,
    PHOTO_RETRY_DELAYS, PLATFORM_CURRENCY, PhotoFetcher, Property, ProviderName,
};
use crate::contact_info;
use crate::listings::{
    self, BoxError, HostListingDetails, ListingDetails, ListingPhoto, ListingService,
    ListingStatus, MIN_SYNCED_PHOTOS, PhotoScreening, PhotoSettlement, PlacedPhoto,
    is_nightly_price,
};

const PHOTO_CHECK_TRIES: usize = 6;
const PHOTO_CHECK_PAUSE: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Incoming {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_guests: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bedrooms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub beds: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bathrooms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nightly_cents: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub photo_count: Option<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SyncPlace {
    pub id: String,
    pub name: String,
    pub address: String,
    pub cover_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub linked_listing_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_listing_id: Option<Uuid>,
    pub details: Incoming,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SyncListing {
    pub id: Uuid,
    pub status: ListingStatus,
    pub address: String,
    pub details: Incoming,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct SyncPreview {
    pub places: Vec<SyncPlace>,
    pub listings: Vec<SyncListing>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pair {
    pub property_id: String,
    pub listing_id: Uuid,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct SyncOutcome {
    pub property_id: String,
    pub listing_id: Uuid,
    pub synced: bool,
    pub photos_queued: usize,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub message: String,
}

#[async_trait]
pub trait Syncer: Send + Sync {
    async fn sync_preview(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
    ) -> Result<SyncPreview, Error>;
    async fn sync(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
        pairs: &[Pair],
    ) -> Result<Vec<SyncOutcome>, Error>;
}

#[async_trait]
pub trait ListingRefresher: Send + Sync {
    async fn details(&self, host_id: Uuid) -> Result<Vec<HostListingDetails>, listings::Error>;
    async fn overwrite(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        details: &ListingDetails,
    ) -> Result<(), listings::Error>;
    async fn photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Vec<ListingPhoto>, listings::Error>;
    async fn checked_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Vec<ListingPhoto>, listings::Error>;
    async fn place_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        data: Vec<u8>,
    ) -> Result<PlacedPhoto, listings::Error>;
    async fn settle_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        settlement: &PhotoSettlement,
    ) -> Result<(), listings::Error>;
}

#[async_trait]
impl ListingRefresher for ListingService {
    async fn details(&self, host_id: Uuid) -> Result<Vec<HostListingDetails>, listings::Error> {
        self.details_for_host(host_id).await
    }

    async fn overwrite(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        details: &ListingDetails,
    ) -> Result<(), listings::Error> {
        self.overwrite_details(host_id, listing_id, details).await
    }

    async fn photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Vec<ListingPhoto>, listings::Error> {
        self.listed_photos(host_id, listing_id).await
    }

    async fn checked_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Vec<ListingPhoto>, listings::Error> {
        ListingService::checked_photos(self, host_id, listing_id).await
    }

    async fn place_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        data: Vec<u8>,
    ) -> Result<PlacedPhoto, listings::Error> {
        self.sync_photo(host_id, listing_id, content_type, data)
            .await
    }

    async fn settle_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        settlement: &PhotoSettlement,
    ) -> Result<(), listings::Error> {
        ListingService::settle_photos(self, host_id, listing_id, settlement).await
    }
}

pub(super) fn incoming_from(property: &Property) -> Incoming {
    let draft = draft_from(property);
    let knows_rooms = draft.beds > 0;
    let photo_count = property.photo_urls.len().min(MAX_PHOTOS_PER_LISTING);
    Incoming {
        title: (draft.title.len() >= 4).then_some(draft.title),
        description: (draft.description.len() >= 20).then_some(draft.description),
        max_guests: (draft.max_guests > 0).then_some(draft.max_guests),
        bedrooms: knows_rooms.then_some(draft.bedrooms),
        beds: knows_rooms.then_some(draft.beds),
        bathrooms: (draft.bathrooms >= 0.5).then_some(draft.bathrooms),
        nightly_cents: Some(property.nightly_cents)
            .filter(|_| property.currency.eq_ignore_ascii_case(PLATFORM_CURRENCY))
            .filter(|cents| is_nightly_price(*cents)),
        photo_count: (photo_count >= MIN_SYNCED_PHOTOS).then_some(photo_count),
    }
}

fn merged(ours: &ListingDetails, theirs: Incoming) -> ListingDetails {
    ListingDetails {
        title: theirs.title.unwrap_or_else(|| ours.title.clone()),
        description: theirs
            .description
            .unwrap_or_else(|| ours.description.clone()),
        max_guests: theirs.max_guests.unwrap_or(ours.max_guests),
        bedrooms: theirs.bedrooms.unwrap_or(ours.bedrooms),
        beds: theirs.beds.unwrap_or(ours.beds),
        bathrooms: theirs.bathrooms.unwrap_or(ours.bathrooms),
        nightly_cents: theirs.nightly_cents.or(ours.nightly_cents),
    }
}

fn one_line(parts: [&str; 3]) -> String {
    parts
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

fn shown(listing: HostListingDetails) -> SyncListing {
    let details = listing.details;
    SyncListing {
        id: listing.id,
        status: listing.status,
        address: one_line([&listing.line1, &listing.city, &listing.region]),
        details: Incoming {
            title: Some(details.title),
            description: Some(details.description),
            max_guests: Some(details.max_guests),
            bedrooms: Some(details.bedrooms),
            beds: Some(details.beds),
            bathrooms: Some(details.bathrooms),
            nightly_cents: details.nightly_cents,
            photo_count: Some(listing.photo_count),
        },
    }
}

fn only_one_each(keys: impl Iterator<Item = (String, Uuid)>) -> Taken {
    let mut found = Taken::new();
    for (key, id) in keys {
        found
            .entry(key)
            .and_modify(|only| *only = None)
            .or_insert(Some(id));
    }
    found
}

fn suggestions(
    properties: &[Property],
    listings: &[HostListingDetails],
    linked: &HashMap<String, Uuid>,
) -> HashMap<String, Uuid> {
    let settled: HashSet<Uuid> = linked.values().copied().collect();
    let open = || {
        listings
            .iter()
            .filter(|listing| !settled.contains(&listing.id))
    };
    let by_name = only_one_each(open().map(|listing| {
        (
            listing_key(&listing.details.title, &listing.city),
            listing.id,
        )
    }));
    let by_street = only_one_each(
        open()
            .filter(|listing| !listing.line1.trim().is_empty())
            .map(|listing| (street_key(&listing.line1, &listing.city), listing.id)),
    );
    let mut wanted: HashMap<Uuid, Vec<&str>> = HashMap::new();
    for property in properties
        .iter()
        .filter(|property| !linked.contains_key(&property.id))
    {
        let draft = draft_from(property);
        let named = by_name.get(&listing_key(&draft.title, &draft.address.city));
        let placed = by_street.get(&street_key(&draft.address.line1, &draft.address.city));
        if let Some(listing_id) = named.copied().flatten().or(placed.copied().flatten()) {
            wanted.entry(listing_id).or_default().push(&property.id);
        }
    }
    wanted
        .into_iter()
        .filter_map(|(listing_id, places)| match places.as_slice() {
            [only] => Some(((*only).to_owned(), listing_id)),
            _ => None,
        })
        .collect()
}

fn refusal(error: &listings::Error) -> String {
    match error {
        listings::Error::ListingContact => contact_info::NOTICE.to_owned(),
        error if error.is_invalid_listing() => "Some details are not accepted".to_owned(),
        _ => "We could not update this one, try again".to_owned(),
    }
}

impl ImportService {
    fn refresher(&self, provider: &ProviderName) -> Result<&Arc<dyn ListingRefresher>, Error> {
        self.refresher
            .as_ref()
            .filter(|_| *provider == ProviderName::HOSPITABLE)
            .ok_or(Error::UnknownProvider)
    }

    fn replace_photos_later(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        property: &Property,
        refresher: &Arc<dyn ListingRefresher>,
    ) -> usize {
        let addresses: Vec<String> = property
            .photo_urls
            .iter()
            .take(MAX_PHOTOS_PER_LISTING)
            .cloned()
            .collect();
        if addresses.len() < MIN_SYNCED_PHOTOS {
            return 0;
        }
        let queued = addresses.len();
        let Some(claim) = Claim::take(host_id, listing_id, queued, &self.filling) else {
            return 0;
        };
        let swap = PhotoSwap {
            photos: self.photos.clone(),
            refresher: refresher.clone(),
            host_id,
            claim,
        };
        let slots = self.photo_slots.clone();
        (self.in_background)(Box::pin(async move {
            let Ok(_slot) = slots.acquire_owned().await else {
                return;
            };
            swap.run(&addresses).await;
        }));
        queued
    }
}

#[async_trait]
impl Syncer for ImportService {
    async fn sync_preview(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
    ) -> Result<SyncPreview, Error> {
        let refresher = self.refresher(provider)?;
        let properties = self.read(host_id, provider, credentials).await?;
        let listings = refresher
            .details(host_id)
            .await
            .map_err(|error| Error::Other(error.into()))?;
        let links = match &self.links {
            Some(links) => links.linked(host_id, provider).await?,
            None => Vec::new(),
        };
        let linked: HashMap<String, Uuid> = links
            .into_iter()
            .filter(|link| listings.iter().any(|listing| listing.id == link.listing_id))
            .map(|link| (link.property_id, link.listing_id))
            .collect();
        let suggested = suggestions(&properties, &listings, &linked);
        let places = properties
            .iter()
            .map(|property| {
                let draft = draft_from(property);
                let address = &draft.address;
                SyncPlace {
                    id: property.id.clone(),
                    address: one_line([&address.line1, &address.city, &address.region]),
                    name: draft.title,
                    cover_url: property
                        .photo_urls
                        .first()
                        .map(|address| with_scheme(address))
                        .unwrap_or_default(),
                    linked_listing_id: linked.get(&property.id).copied(),
                    suggested_listing_id: suggested.get(&property.id).copied(),
                    details: incoming_from(property),
                }
            })
            .collect();
        Ok(SyncPreview {
            places,
            listings: listings.into_iter().map(shown).collect(),
        })
    }

    async fn sync(
        &self,
        host_id: Uuid,
        provider: &ProviderName,
        credentials: &Credentials,
        pairs: &[Pair],
    ) -> Result<Vec<SyncOutcome>, Error> {
        let refresher = self.refresher(provider)?;
        let links = self.links.as_ref().ok_or(Error::UnknownProvider)?;
        if pairs.is_empty() {
            return Err(Error::NothingSelected);
        }
        if pairs.len() > MAX_PROPERTIES_PER_BATCH {
            return Err(Error::TooManySelected);
        }
        let places: HashSet<&str> = pairs.iter().map(|pair| pair.property_id.as_str()).collect();
        let matched: HashSet<Uuid> = pairs.iter().map(|pair| pair.listing_id).collect();
        if places.len() != pairs.len() || matched.len() != pairs.len() {
            return Err(Error::PairedTwice);
        }
        let properties = self.read(host_id, provider, credentials).await?;
        let listings = refresher
            .details(host_id)
            .await
            .map_err(|error| Error::Other(error.into()))?;
        let found: Vec<_> = pairs
            .iter()
            .map(|pair| {
                let property = properties
                    .iter()
                    .find(|property| property.id == pair.property_id);
                let listing = listings
                    .iter()
                    .find(|listing| listing.id == pair.listing_id);
                (pair, property.zip(listing))
            })
            .collect();
        let chosen: Vec<Link> = found
            .iter()
            .filter(|(_, both)| both.is_some())
            .map(|(pair, _)| Link {
                listing_id: pair.listing_id,
                property_id: pair.property_id.clone(),
            })
            .collect();
        if !chosen.is_empty() {
            links.relink(host_id, provider, &chosen).await?;
        }
        let mut outcomes = Vec::new();
        for (pair, both) in found {
            let mut outcome = SyncOutcome {
                property_id: pair.property_id.clone(),
                listing_id: pair.listing_id,
                ..SyncOutcome::default()
            };
            if let Some((property, listing)) = both {
                let wanted = merged(&listing.details, incoming_from(property));
                let updated = if wanted == listing.details {
                    Ok(())
                } else {
                    refresher.overwrite(host_id, listing.id, &wanted).await
                };
                match updated {
                    Ok(()) => {
                        outcome.synced = true;
                        outcome.photos_queued =
                            self.replace_photos_later(host_id, listing.id, property, refresher);
                    }
                    Err(error) => {
                        tracing::warn!(listing = %listing.id, %error, "sync listing details");
                        outcome.message = refusal(&error);
                    }
                }
            } else {
                outcome.message = "We could not find this place any more".to_owned();
            }
            outcomes.push(outcome);
        }
        if outcomes.iter().any(|outcome| outcome.synced)
            && let Some(connections) = &self.connections
            && let Err(error) = connections.imported(host_id, provider).await
        {
            tracing::warn!(host = %host_id, %error, "record property system sync");
        }
        Ok(outcomes)
    }
}

#[derive(Debug, thiserror::Error)]
enum SwapError {
    #[error("the photos took too long")]
    TooSlow,
    #[error("only {0} photos could be used")]
    TooFew(usize),
    #[error("{0}")]
    Photo(#[source] BoxError),
    #[error("{0}")]
    Listing(#[from] listings::Error),
}

struct PhotoSwap {
    photos: Arc<dyn PhotoFetcher>,
    refresher: Arc<dyn ListingRefresher>,
    host_id: Uuid,
    claim: Claim,
}

impl PhotoSwap {
    async fn run(self, addresses: &[String]) {
        let listing_id = self.claim.listing_id;
        let mut added = Vec::new();
        let swapped = tokio::time::timeout(PHOTO_JOB_DEADLINE, self.swap(addresses, &mut added))
            .await
            .unwrap_or(Err(SwapError::TooSlow));
        let Err(error) = swapped else {
            return;
        };
        tracing::warn!(listing = %listing_id, %error, "keep the photos a listing already had");
        self.claim.update(|fill| fill.saved = 0);
        if added.is_empty() {
            return;
        }
        let undo = PhotoSettlement {
            remove: added,
            first: Vec::new(),
            undoing: true,
        };
        if let Err(error) = self
            .refresher
            .settle_photos(self.host_id, listing_id, &undo)
            .await
        {
            tracing::error!(listing = %listing_id, %error, "take back synced photos");
        }
    }

    async fn swap(&self, addresses: &[String], added: &mut Vec<Uuid>) -> Result<(), SwapError> {
        let (host_id, listing_id) = (self.host_id, self.claim.listing_id);
        let before = self.refresher.photos(host_id, listing_id).await?;
        let mut wanted: Vec<Uuid> = Vec::new();
        for address in addresses {
            match self.copy(address).await {
                Ok(PlacedPhoto::Added(id)) => {
                    added.push(id);
                    wanted.push(id);
                }
                Ok(PlacedPhoto::AlreadyThere(id)) if wanted.contains(&id) => {}
                Ok(PlacedPhoto::AlreadyThere(id)) => wanted.push(id),
                Err(error) if worth_another_try(&error) => return Err(SwapError::Photo(error)),
                Err(error) => {
                    tracing::warn!(listing = %listing_id, %error, "skip a synced photo");
                    continue;
                }
            }
            self.claim.update(|fill| fill.saved += 1);
        }
        let after = self.checked().await?;
        let refused = |id: &Uuid| {
            after
                .iter()
                .any(|photo| photo.id == *id && photo.screening == PhotoScreening::REFUSED)
        };
        let usable = after
            .iter()
            .filter(|photo| wanted.contains(&photo.id) && photo.screening == PhotoScreening::PASSED)
            .count();
        if usable < MIN_SYNCED_PHOTOS {
            return Err(SwapError::TooFew(usable));
        }
        let (dropped, first): (Vec<Uuid>, Vec<Uuid>) = wanted.into_iter().partition(refused);
        let remove = before
            .iter()
            .map(|photo| photo.id)
            .filter(|id| !first.contains(id))
            .chain(dropped)
            .collect();
        let settlement = PhotoSettlement {
            remove,
            first,
            undoing: false,
        };
        self.refresher
            .settle_photos(host_id, listing_id, &settlement)
            .await?;
        Ok(())
    }

    async fn copy(&self, address: &str) -> Result<PlacedPhoto, BoxError> {
        for delay in PHOTO_RETRY_DELAYS {
            match self.copy_once(address).await {
                Err(error) if worth_another_try(&error) => tokio::time::sleep(delay).await,
                settled => return settled,
            }
        }
        self.copy_once(address).await
    }

    async fn copy_once(&self, address: &str) -> Result<PlacedPhoto, BoxError> {
        let (data, content_type) = self.photos.fetch(address).await?;
        Ok(self
            .refresher
            .place_photo(self.host_id, self.claim.listing_id, &content_type, data)
            .await?)
    }

    async fn checked(&self) -> Result<Vec<ListingPhoto>, listings::Error> {
        for _ in 1..PHOTO_CHECK_TRIES {
            match self
                .refresher
                .checked_photos(self.host_id, self.claim.listing_id)
                .await
            {
                Err(error) if error.is_temporary() => tokio::time::sleep(PHOTO_CHECK_PAUSE).await,
                settled => return settled,
            }
        }
        self.refresher
            .checked_photos(self.host_id, self.claim.listing_id)
            .await
    }
}

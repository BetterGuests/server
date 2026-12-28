use super::*;
use crate::listings::{
    CreateListingInput, HostListingDetails, ListingDetails, ListingPhoto, ListingService,
    ListingStatus, PhotoScreening, PhotoSettlement, PlacedPhoto, PostgresListingStore,
};
use crate::testing;

struct RefresherStub {
    listings: Vec<HostListingDetails>,
    overwritten: Mutex<Vec<(Uuid, ListingDetails)>>,
    photos: Mutex<Vec<ListingPhoto>>,
    refuse: Option<fn() -> listings::Error>,
    refused_photo: &'static str,
}

impl RefresherStub {
    fn new(listings: Vec<HostListingDetails>) -> Self {
        Self {
            listings,
            overwritten: Mutex::default(),
            photos: Mutex::default(),
            refuse: None,
            refused_photo: "nothing",
        }
    }

    fn with_photos(self, keys: &[&str]) -> Self {
        *self.photos.lock().unwrap() = keys.iter().map(|key| photo(key)).collect();
        self
    }

    fn keys(&self) -> Vec<String> {
        let photos = self.photos.lock().unwrap();
        photos
            .iter()
            .map(|photo| photo.object_key.clone())
            .collect()
    }
}

fn photo(key: &str) -> ListingPhoto {
    ListingPhoto {
        id: Uuid::new_v4(),
        object_key: key.to_owned(),
        screening: PhotoScreening::PASSED,
        ..ListingPhoto::default()
    }
}

#[async_trait]
impl ListingRefresher for RefresherStub {
    async fn details(&self, _: Uuid) -> Result<Vec<HostListingDetails>, listings::Error> {
        Ok(self.listings.clone())
    }

    async fn overwrite(
        &self,
        _: Uuid,
        listing_id: Uuid,
        details: &ListingDetails,
    ) -> Result<(), listings::Error> {
        if let Some(refuse) = self.refuse {
            return Err(refuse());
        }
        self.overwritten
            .lock()
            .unwrap()
            .push((listing_id, details.clone()));
        Ok(())
    }

    async fn photos(&self, _: Uuid, _: Uuid) -> Result<Vec<ListingPhoto>, listings::Error> {
        Ok(self.photos.lock().unwrap().clone())
    }

    async fn checked_photos(&self, _: Uuid, _: Uuid) -> Result<Vec<ListingPhoto>, listings::Error> {
        let mut photos = self.photos.lock().unwrap();
        for photo in photos.iter_mut() {
            if photo.object_key == self.refused_photo {
                photo.screening = PhotoScreening::REFUSED;
            }
        }
        Ok(photos.clone())
    }

    async fn place_photo(
        &self,
        _: Uuid,
        _: Uuid,
        _: &str,
        data: Vec<u8>,
    ) -> Result<PlacedPhoto, listings::Error> {
        let key = String::from_utf8(data).unwrap();
        let mut photos = self.photos.lock().unwrap();
        if let Some(twin) = photos.iter().find(|photo| photo.object_key == key) {
            return Ok(PlacedPhoto::AlreadyThere(twin.id));
        }
        let added = photo(&key);
        let id = added.id;
        photos.push(added);
        Ok(PlacedPhoto::Added(id))
    }

    async fn settle_photos(
        &self,
        _: Uuid,
        _: Uuid,
        settlement: &PhotoSettlement,
    ) -> Result<(), listings::Error> {
        let mut photos = self.photos.lock().unwrap();
        photos.retain(|photo| !settlement.remove.contains(&photo.id));
        photos.sort_by_key(|photo| {
            settlement
                .first
                .iter()
                .position(|id| *id == photo.id)
                .unwrap_or(usize::MAX)
        });
        Ok(())
    }
}

#[derive(Default)]
struct LinkBook(Mutex<Vec<Link>>);

#[async_trait]
impl PropertyLinks for LinkBook {
    async fn link(&self, _: Uuid, _: &ProviderName, _: &[Link]) -> Result<(), Error> {
        Ok(())
    }

    async fn relink(&self, _: Uuid, _: &ProviderName, links: &[Link]) -> Result<(), Error> {
        self.0.lock().unwrap().extend(links.iter().cloned());
        Ok(())
    }

    async fn linked(&self, _: Uuid, _: &ProviderName) -> Result<Vec<Link>, Error> {
        Ok(self.0.lock().unwrap().clone())
    }

    async fn property_for(&self, _: Uuid) -> Result<Option<LinkedProperty>, Error> {
        Ok(None)
    }
}

const DESCRIPTION: &str = "A quiet place by the river with a long porch.";

fn property(id: &str, title: &str, line1: &str) -> Property {
    Property {
        id: id.to_owned(),
        title: title.to_owned(),
        description: DESCRIPTION.to_owned(),
        address: Address {
            line1: line1.to_owned(),
            city: "Bend".to_owned(),
            country_code: "US".to_owned(),
            latitude: 44.0,
            longitude: -121.0,
            ..Address::default()
        },
        max_guests: 6,
        bedrooms: 3,
        beds: 4,
        bathrooms: 2.5,
        nightly_cents: 25_000,
        currency: "USD".to_owned(),
        ..Property::default()
    }
}

fn listing(title: &str, line1: &str) -> HostListingDetails {
    HostListingDetails {
        id: Uuid::new_v4(),
        status: ListingStatus::PUBLISHED,
        line1: line1.to_owned(),
        city: "Bend".to_owned(),
        photo_count: 5,
        details: ListingDetails {
            title: title.to_owned(),
            description: "What it said here before the sync.".to_owned(),
            max_guests: 2,
            bedrooms: 1,
            beds: 1,
            bathrooms: 1.0,
            nightly_cents: Some(10_000),
        },
        ..HostListingDetails::default()
    }
}

fn pair(property_id: &str, listing_id: Uuid) -> Pair {
    Pair {
        property_id: property_id.to_owned(),
        listing_id,
    }
}

fn syncing(
    properties: Vec<Property>,
    refresher: &Arc<RefresherStub>,
) -> (ImportService, Arc<LinkBook>, Work) {
    let links = Arc::new(LinkBook::default());
    let (service, work) = import_service(
        ProviderName::HOSPITABLE,
        Arc::new(SourceStub(properties)),
        refresher
            .listings
            .iter()
            .map(|listing| HostListing {
                id: listing.id,
                title: listing.details.title.clone(),
                city: listing.city.clone(),
                ..HostListing::default()
            })
            .collect(),
        Arc::new(WriterStub::default()),
    );
    let service = service
        .with_links(links.clone())
        .with_sync(refresher.clone());
    (service, links, work)
}

async fn sync(service: &ImportService, pairs: &[Pair]) -> Result<Vec<SyncOutcome>, Error> {
    service
        .sync(
            Uuid::nil(),
            &ProviderName::HOSPITABLE,
            &secret("key"),
            pairs,
        )
        .await
}

#[tokio::test]
async fn drifted_places_are_suggested_by_name_then_street_and_never_guessed() {
    let renamed = listing("Old name", "12 Pine Rd.");
    let same_name = listing("River House", "elsewhere");
    let left = listing("Twin left", "9 Elm St");
    let right = listing("Twin right", "9 Elm St");
    let refresher = Arc::new(RefresherStub::new(vec![
        renamed.clone(),
        same_name.clone(),
        left,
        right,
    ]));
    let (service, links, _) = syncing(
        vec![
            property("p-street", "Brand new name", "12 pine rd"),
            property("p-name", "river  house", "1 Other Way"),
            property("p-twin", "Twin", "9 Elm St"),
        ],
        &refresher,
    );

    let preview = service
        .sync_preview(Uuid::nil(), &ProviderName::HOSPITABLE, &secret("key"))
        .await
        .unwrap();

    let suggested: Vec<_> = preview
        .places
        .iter()
        .map(|place| place.suggested_listing_id)
        .collect();
    assert_eq!(suggested, [Some(renamed.id), Some(same_name.id), None]);
    assert!(links.0.lock().unwrap().is_empty());
    assert_eq!(preview.listings.len(), 4);
}

#[tokio::test]
async fn places_without_a_street_are_never_matched_by_street() {
    let refresher = Arc::new(RefresherStub::new(vec![listing("Old name", "")]));
    let (service, _, _) = syncing(vec![property("p-1", "New name", "")], &refresher);

    let preview = service
        .sync_preview(Uuid::nil(), &ProviderName::HOSPITABLE, &secret("key"))
        .await
        .unwrap();

    assert_eq!(preview.places[0].suggested_listing_id, None);
    assert_eq!(preview.listings.len(), 1);
}

#[tokio::test]
async fn a_sync_links_the_pair_and_overwrites_what_drifted() {
    let ours = listing("Old name", "12 Pine Rd");
    let refresher = Arc::new(RefresherStub::new(vec![ours.clone()]));
    let (service, links, _) = syncing(vec![property("p-1", "New name", "1 Way")], &refresher);

    let outcomes = sync(&service, &[pair("p-1", ours.id)]).await.unwrap();

    assert!(outcomes[0].synced);
    let expected = ListingDetails {
        title: "Old name".to_owned(),
        description: DESCRIPTION.to_owned(),
        max_guests: 6,
        bedrooms: 3,
        beds: 4,
        bathrooms: 2.5,
        nightly_cents: Some(25_000),
    };
    assert_eq!(
        *refresher.overwritten.lock().unwrap(),
        [(ours.id, expected)]
    );
    assert_eq!(links.0.lock().unwrap()[0].listing_id, ours.id);
}

#[tokio::test]
async fn details_hospitable_does_not_have_stay_as_they_are() {
    let ours = listing("Old name", "12 Pine Rd");
    let refresher = Arc::new(RefresherStub::new(vec![ours.clone()]));
    let bare = Property {
        description: "Short".to_owned(),
        max_guests: 0,
        bedrooms: 0,
        beds: 0,
        bathrooms: 0.0,
        currency: "EUR".to_owned(),
        photo_urls: vec!["only-a-cover".to_owned()],
        ..property("p-1", "New name", "1 Way")
    };
    let (service, _, work) = syncing(vec![bare], &refresher);

    let outcomes = sync(&service, &[pair("p-1", ours.id)]).await.unwrap();

    assert!(outcomes[0].synced);
    assert!(refresher.overwritten.lock().unwrap().is_empty());
    assert_eq!(outcomes[0].photos_queued, 0);
    assert!(work.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_refused_listing_says_why_and_its_photos_are_left_alone() {
    let ours = listing("Old name", "12 Pine Rd");
    let mut refresher = RefresherStub::new(vec![ours.clone()]);
    refresher.refuse = Some(|| listings::Error::ListingContact);
    let refresher = Arc::new(refresher);
    let mut theirs = property("p-1", "New name", "1 Way");
    theirs.photo_urls = names("new", 6);
    let (service, _, work) = syncing(vec![theirs], &refresher);

    let outcomes = sync(
        &service,
        &[pair("p-1", ours.id), pair("p-gone", Uuid::new_v4())],
    )
    .await
    .unwrap();

    assert_eq!(outcomes[0].message, crate::contact_info::NOTICE);
    assert!(!outcomes[0].synced && !outcomes[1].synced);
    assert!(!outcomes[1].message.is_empty());
    assert!(work.lock().unwrap().is_empty());
}

#[tokio::test]
async fn pairs_must_be_one_to_one_and_from_hospitable() {
    let ours = listing("Old name", "12 Pine Rd");
    let refresher = Arc::new(RefresherStub::new(vec![ours.clone()]));
    let (service, links, _) = syncing(vec![property("p-1", "New name", "1 Way")], &refresher);

    let twice = sync(&service, &[pair("p-1", ours.id), pair("p-2", ours.id)]).await;
    assert!(matches!(twice, Err(Error::PairedTwice)));
    let none = sync(&service, &[]).await;
    assert!(matches!(none, Err(Error::NothingSelected)));
    let elsewhere = service
        .sync(
            Uuid::nil(),
            &ProviderName::LODGIFY,
            &secret("key"),
            &[pair("p-1", ours.id)],
        )
        .await;
    assert!(matches!(elsewhere, Err(Error::UnknownProvider)));
    assert!(links.0.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_place_matched_by_hand_is_not_offered_as_a_new_import() {
    let ours = listing("Old name", "12 Pine Rd");
    let refresher = Arc::new(RefresherStub::new(vec![ours.clone()]));
    let (service, _, _) = syncing(vec![property("p-1", "New name", "1 Way")], &refresher);
    sync(&service, &[pair("p-1", ours.id)]).await.unwrap();

    let candidates = service
        .preview(Uuid::nil(), &ProviderName::HOSPITABLE, &secret("key"))
        .await
        .unwrap();

    assert_eq!(candidates[0].state, State::AlreadyAdded);
}

#[tokio::test]
async fn a_preview_leaves_the_name_alone_and_counts_every_photo() {
    let refresher = Arc::new(RefresherStub::new(vec![listing(
        "Splash Mountain",
        "12 Pine Rd",
    )]));
    let mut theirs = property("p-1", "Huge Pool! Sleeps 16, Near Beach", "12 Pine Rd");
    theirs.photo_urls = names("new", 30);
    let (service, _, _) = syncing(vec![theirs], &refresher);

    let preview = service
        .sync_preview(Uuid::nil(), &ProviderName::HOSPITABLE, &secret("key"))
        .await
        .unwrap();

    assert_eq!(preview.places[0].details.title, None);
    assert_eq!(preview.places[0].details.photo_count, Some(30));
    assert_eq!(preview.places[0].details.nightly_cents, Some(25_000));
}

#[tokio::test]
async fn all_thirty_photos_are_copied() {
    let (after, progress) = swap(names("new", 30), with_old_photos(&["old-0"])).await;

    assert_eq!(after.keys(), names("new", 30));
    assert!(progress.done && progress.saved == 30);
}

fn names(prefix: &str, count: usize) -> Vec<String> {
    (0..count)
        .map(|index| format!("{prefix}-{index}"))
        .collect()
}

async fn swap(
    theirs: Vec<String>,
    refresher: RefresherStub,
) -> (Arc<RefresherStub>, PhotoProgress) {
    let ours = refresher.listings[0].clone();
    let refresher = Arc::new(refresher);
    let mut place = property("p-1", "New name", "1 Way");
    place.photo_urls = theirs;
    let (service, _, work) = syncing(vec![place], &refresher);
    sync(&service, &[pair("p-1", ours.id)]).await.unwrap();
    run(&work).await;
    let progress = service.photo_progress(Uuid::nil())[0];
    (refresher, progress)
}

fn with_old_photos(keys: &[&str]) -> RefresherStub {
    RefresherStub::new(vec![listing("Old name", "12 Pine Rd")]).with_photos(keys)
}

#[tokio::test]
async fn photos_are_replaced_in_hospitable_order_and_shared_ones_are_kept() {
    let old = with_old_photos(&["old-0", "new-3", "old-1"]);
    let kept = old.photos.lock().unwrap()[1].id;

    let (after, progress) = swap(names("new", 6), old).await;

    assert_eq!(after.keys(), names("new", 6));
    assert_eq!(after.photos.lock().unwrap()[3].id, kept);
    assert!(progress.done && progress.saved == 6);
}

#[tokio::test]
async fn a_missing_or_refused_photo_is_skipped() {
    let mut old = with_old_photos(&["old-0"]);
    old.refused_photo = "new-0";
    let mut theirs = names("new", 6);
    theirs.push("broken".to_owned());

    let (after, _) = swap(theirs, old).await;

    assert_eq!(after.keys(), names("new", 6)[1..]);
}

#[tokio::test]
async fn old_photos_come_back_when_too_few_new_ones_work() {
    let mut old = with_old_photos(&["old-0", "old-1"]);
    old.refused_photo = "new-0";

    let (after, progress) = swap(names("new", 5), old).await;

    assert_eq!(after.keys(), ["old-0", "old-1"]);
    assert!(progress.done && progress.saved == 0);
}

async fn stored_listing(service: &ListingService, host: Uuid) -> Uuid {
    let input = CreateListingInput {
        title: "Old name".to_owned(),
        description: DESCRIPTION.to_owned(),
        address: Address {
            line1: format!("4 Fir Road {}", testing::unique_street_code()),
            city: "Bend".to_owned(),
            country_code: "US".to_owned(),
            ..Address::default()
        },
        listing_type: ListingType::ENTIRE_PLACE,
        property_type: PropertyType::CABIN,
        max_guests: 2,
        minimum_age_to_book: 18,
        bedrooms: 1,
        beds: 1,
        bathrooms: 1.0,
        ..CreateListingInput::default()
    };
    service.create_listing(host, input).await.unwrap().id
}

#[tokio::test]
async fn relinking_moves_a_property_and_refuses_another_hosts_listing() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let stranger = testing::signed_up_account(&pool).await;
    let service = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())));
    let first = stored_listing(&service, host).await;
    let second = stored_listing(&service, host).await;
    let links = PostgresConnectionStore::new(pool);
    let link = |listing_id| Link {
        listing_id,
        property_id: "h-1".to_owned(),
    };
    let hospitable = ProviderName::HOSPITABLE;

    links
        .relink(host, &hospitable, &[link(first)])
        .await
        .unwrap();
    links
        .relink(host, &hospitable, &[link(second)])
        .await
        .unwrap();
    assert_eq!(
        links.linked(host, &hospitable).await.unwrap(),
        [link(second)]
    );

    let stolen = links.relink(stranger, &hospitable, &[link(first)]).await;
    assert!(stolen.is_err());
    assert!(
        links
            .linked(stranger, &hospitable)
            .await
            .unwrap()
            .is_empty()
    );
}

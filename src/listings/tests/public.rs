use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{Method, StatusCode, header};
use axum::response::Response;
use uuid::Uuid;

use super::super::public::MAX_REUSED_PHOTO_LINKS;
use super::super::*;
use super::stubs::*;
use crate::web::MaybeUser;

#[derive(Default)]
struct CountingSigner {
    calls: Mutex<usize>,
    down: Mutex<bool>,
}

#[async_trait]
impl PhotoSigner for CountingSigner {
    async fn presign_download(&self, key: &str, _: Duration) -> Result<String, BoxError> {
        if *lock(&self.down) {
            return Err("no credentials".into());
        }
        let mut calls = lock(&self.calls);
        *calls += 1;
        Ok(format!("https://storage.test/{key}?sig={calls}"))
    }
}

const HOUR: Duration = Duration::from_secs(60 * 60);

async fn signed(signer: &ReusedPhotoSigner, key: &str, lifetime: Duration) -> String {
    signer
        .presign_download(key, lifetime)
        .await
        .expect("signed")
}

fn counting() -> ReusedPhotoSigner {
    ReusedPhotoSigner::new(Arc::new(CountingSigner::default()))
}

#[tokio::test]
async fn a_photo_link_is_reused_only_while_half_its_lifetime_remains() {
    for (later, reused) in [
        (0, true),
        (30 * 60 - 1, true),
        (30 * 60, false),
        (2 * 60 * 60, false),
    ] {
        let now = Arc::new(Mutex::new(Instant::now()));
        let mut signer = counting();
        let clock = now.clone();
        signer.now = Box::new(move || *lock(&clock));
        let first = signed(&signer, "listings/a/0.jpg", HOUR).await;
        *lock(&now) += Duration::from_secs(later);
        let second = signed(&signer, "listings/a/0.jpg", HOUR).await;
        assert_eq!(first == second, reused, "{later}");
    }
}

#[tokio::test]
async fn photo_links_are_not_shared_across_keys_or_lifetimes() {
    let signer = counting();
    let first = signed(&signer, "listings/a/0.jpg", HOUR).await;
    assert_ne!(first, signed(&signer, "listings/a/1.jpg", HOUR).await);
    assert_ne!(
        first,
        signed(&signer, "listings/a/0.jpg", Duration::from_secs(60)).await
    );
}

#[tokio::test]
async fn failed_photo_signing_is_not_remembered() {
    let source = Arc::new(CountingSigner::default());
    *lock(&source.down) = true;
    let signer = ReusedPhotoSigner::new(source.clone());
    assert!(
        signer
            .presign_download("listings/a/0.jpg", HOUR)
            .await
            .is_err()
    );
    *lock(&source.down) = false;
    assert!(!signed(&signer, "listings/a/0.jpg", HOUR).await.is_empty());
}

#[tokio::test]
async fn remembered_photo_links_stay_bounded() {
    let signer = counting();
    for index in 0..MAX_REUSED_PHOTO_LINKS + 10 {
        signed(&signer, &format!("listings/a/{index}.jpg"), HOUR).await;
    }
    assert!(signer.links.lock().await.len() <= MAX_REUSED_PHOTO_LINKS);
}

#[tokio::test]
async fn concurrent_requests_for_one_photo_receive_one_link() {
    let signer = Arc::new(counting());
    let requests = (0..20).map(|_| {
        let signer = signer.clone();
        tokio::spawn(async move { signed(&signer, "listings/a/0.jpg", HOUR).await })
    });
    let urls = futures_util::future::join_all(requests).await;
    let urls: Vec<String> = urls.into_iter().map(|url| url.expect("task")).collect();
    assert!(urls.iter().all(|url| *url == urls[0]), "{urls:?}");
}

#[derive(Default)]
struct PublishedStub {
    listings: Vec<PublicListing>,
    failure: Option<&'static str>,
}

#[async_trait]
impl PublishedListingReader for PublishedStub {
    async fn list_published(&self) -> Result<Vec<PublicListing>, Error> {
        match self.failure {
            Some(failure) => Err(Error::Other(failure.into())),
            None => Ok(self.listings.clone()),
        }
    }

    async fn get_published(&self, id: Uuid) -> Result<PublicListing, Error> {
        self.list_published()
            .await?
            .into_iter()
            .find(|listing| listing.id == id)
            .ok_or(Error::ListingNotFound)
    }
}

struct SignerStub {
    down: bool,
}

#[async_trait]
impl PhotoSigner for SignerStub {
    async fn presign_download(&self, key: &str, _: Duration) -> Result<String, BoxError> {
        if self.down {
            return Err("no credentials".into());
        }
        Ok(format!("https://storage.test/{key}?sig=1"))
    }
}

fn sample_listing() -> PublicListing {
    let photo = |position| ListingPhoto {
        id: Uuid::new_v4(),
        object_key: format!("listings/a/{position}.jpg"),
        position,
        ..ListingPhoto::default()
    };
    PublicListing {
        id: Uuid::new_v4(),
        title: "Beach Breeze Inn".to_owned(),
        location: PublicLocation {
            city: "Pompano Beach".to_owned(),
            region: "Florida".to_owned(),
            country_code: "US".to_owned(),
            latitude: 26.237891,
            longitude: -80.124567,
        },
        photos: vec![photo(0), photo(1)],
        ..PublicListing::default()
    }
}

fn service_over(listings: Vec<PublicListing>, down: Option<bool>) -> PublicListingService {
    let signer = down.map(|down| Arc::new(SignerStub { down }) as Arc<dyn PhotoSigner>);
    let reader = PublishedStub {
        listings,
        failure: None,
    };
    PublicListingService::new(Arc::new(reader), signer)
}

#[tokio::test]
async fn listing_published_signs_every_photo_and_rounds_coordinates() {
    let service = service_over(vec![sample_listing()], Some(false));
    let result = service.list_published().await.expect("list");
    for photo in &result[0].photos {
        assert!(photo.url.starts_with("https://storage.test/listings/a/"));
    }
    assert_eq!(
        (result[0].location.latitude, result[0].location.longitude),
        (26.24, -80.12)
    );
}

#[tokio::test]
async fn public_listings_offer_a_card_link_only_for_resized_photos() {
    let mut listing = sample_listing();
    listing.photos[0].object_key = "listings/a/one.sized.jpg".to_owned();
    let service = service_over(vec![listing], Some(false));
    let result = service.list_published().await.expect("list");
    let [resized, original] = &result[0].photos[..] else {
        panic!("two photos");
    };
    assert!(resized.card_url.contains("listings/a/one.card.jpg"));
    assert!(resized.url.contains("one.sized.jpg"));
    assert!(original.card_url.is_empty());
}

#[tokio::test]
async fn an_unknown_listing_is_not_found_and_signing_failures_surface() {
    let service = service_over(Vec::new(), Some(false));
    let outcome = service.get_published(Uuid::new_v4()).await;
    assert!(matches!(outcome, Err(Error::ListingNotFound)));

    let failing = service_over(vec![sample_listing()], Some(true));
    assert!(failing.list_published().await.is_err());

    let unsigned = service_over(vec![sample_listing()], None);
    let result = unsigned.list_published().await.expect("list");
    assert!(result.len() == 1 && result[0].photos[0].url.is_empty());
}

fn public_api(listings: Vec<PublicListing>) -> Arc<ListingApi> {
    let service = service_over(listings, Some(false));
    Arc::new(ListingApi::new().with_public_reader(Arc::new(service)))
}

fn listing_params(id: &str) -> Path<HashMap<String, String>> {
    Path([("listing_id".to_owned(), id.to_owned())].into())
}

async fn text_of(response: Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("body");
    String::from_utf8(bytes.to_vec()).expect("utf-8")
}

#[tokio::test]
async fn the_public_list_hides_object_keys() {
    let response = list_listings(State(public_api(vec![sample_listing()]))).await;
    assert_eq!(response.status(), StatusCode::OK);
    let body = text_of(response).await;
    assert!(!body.contains("object_key") && body.contains("listings/a/0.jpg?"));
    let parsed: serde_json::Value = serde_json::from_str(&body).expect("json");
    assert_eq!(parsed["listings"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn an_empty_public_list_is_null_like_before() {
    let response = list_listings(State(public_api(Vec::new()))).await;
    assert_eq!(text_of(response).await, "{\"listings\":null}\n");
}

#[tokio::test]
async fn getting_one_public_listing_maps_bad_and_unknown_ids() {
    let listing = sample_listing();
    let api = public_api(vec![listing.clone()]);
    let get = |id: String| get_listing(State(api.clone()), listing_params(&id));

    assert_eq!(
        get("not-a-uuid".to_owned()).await.status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        get(Uuid::new_v4().to_string()).await.status(),
        StatusCode::NOT_FOUND
    );
    let found = get(listing.id.to_string()).await;
    assert_eq!(found.status(), StatusCode::OK);
    assert!(text_of(found).await.contains("sig=1"));
}

#[tokio::test]
async fn the_cover_redirects_to_the_first_photo_of_a_published_listing() {
    let listing = sample_listing();
    let api = public_api(vec![listing.clone()]);
    for (id, wanted) in [
        (listing.id.to_string(), StatusCode::FOUND),
        (Uuid::new_v4().to_string(), StatusCode::NOT_FOUND),
        ("nope".to_owned(), StatusCode::BAD_REQUEST),
    ] {
        let response = cover(State(api.clone()), Method::GET, listing_params(&id)).await;
        assert_eq!(response.status(), wanted, "{id}");
        if wanted == StatusCode::FOUND {
            assert_eq!(
                response.headers()[header::LOCATION],
                "https://storage.test/listings/a/0.jpg?sig=1"
            );
            assert_eq!(
                text_of(response).await,
                "<a href=\"https://storage.test/listings/a/0.jpg?sig=1\">Found</a>.\n\n"
            );
        }
    }
}

struct HostReaderStub {
    asked: Mutex<Option<Uuid>>,
}

#[async_trait]
impl HostListingReader for HostReaderStub {
    async fn list_for_host(&self, host_id: Uuid) -> Result<Vec<HostListing>, Error> {
        *lock(&self.asked) = Some(host_id);
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn host_listings_are_asked_only_for_the_signed_in_host() {
    let reader = Arc::new(HostReaderStub {
        asked: Mutex::default(),
    });
    let api = Arc::new(ListingApi::new().with_host_reader(reader.clone()));
    let host_id = Uuid::new_v4();

    let response = list_host_listings(State(api.clone()), MaybeUser(Some(host_id))).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(*lock(&reader.asked), Some(host_id));
    assert_eq!(text_of(response).await, "{\"listings\":[]}\n");

    let refused = list_host_listings(State(api), MaybeUser(None)).await;
    assert_eq!(refused.status(), StatusCode::UNAUTHORIZED);
}

struct FailingCreator;

#[async_trait]
impl ListingCreator for FailingCreator {
    async fn create_listing(&self, _: Uuid, _: CreateListingInput) -> Result<Listing, Error> {
        Err(Error::Other("column l.published_at does not exist".into()))
    }
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        lock(&self.0).extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn server_errors_log_their_cause_without_exposing_it() {
    let cause = "column l.published_at does not exist";
    let api = Arc::new(
        ListingApi::new()
            .with_creator(Arc::new(FailingCreator))
            .with_public_reader(Arc::new(PublishedStub {
                listings: Vec::new(),
                failure: Some(cause),
            })),
    );
    for operation in [
        "list published listings",
        "get published listing",
        "create listing",
    ] {
        let logs = Logs::default();
        let writer = logs.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let guard = tracing::subscriber::set_default(subscriber);
        let response = match operation {
            "list published listings" => list_listings(State(api.clone())).await,
            "get published listing" => {
                let id = Uuid::new_v4().to_string();
                get_listing(State(api.clone()), listing_params(&id)).await
            }
            _ => {
                create_listing(
                    State(api.clone()),
                    MaybeUser(Some(Uuid::new_v4())),
                    Body::from("{}"),
                )
                .await
            }
        };
        drop(guard);
        assert_eq!(response.status(), StatusCode::INTERNAL_SERVER_ERROR);
        assert!(!text_of(response).await.contains(cause));
        let logged = String::from_utf8(lock(&logs.0).clone()).expect("utf-8");
        assert!(
            logged.contains(operation) && logged.contains(cause),
            "{operation}: {logged}"
        );
    }
}

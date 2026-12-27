use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use uuid::Uuid;

use super::super::*;
use super::stubs::*;
use crate::web::MaybeUser;

#[tokio::test]
async fn create_listing_saves_a_draft_for_the_host() {
    let store = Arc::new(ListingStoreStub::default());
    let mut service = ListingService::new(store.clone());
    let host_id = Uuid::new_v4();
    let listing_id = Uuid::new_v4();
    service.new_id = Arc::new(move || listing_id);
    let now: DateTime<Utc> = "2026-11-06T19:00:00Z".parse().expect("time");
    service.now = Arc::new(move || now);

    let listing = service
        .create_listing(host_id, valid_create_input())
        .await
        .expect("create");

    assert_eq!(
        (listing.id, listing.host_id, &listing.status),
        (listing_id, host_id, &ListingStatus::DRAFT)
    );
    assert_eq!(listing.created_at, now);
    assert_eq!(listing.amenities, vec![Amenity::WIFI, Amenity::KITCHEN]);
    assert!(listing.photos.is_empty());
    let (user_id, saved) = lock(&store.saved).clone().expect("saved");
    assert_eq!((user_id, saved.id), (host_id, listing.id));
}

#[tokio::test]
async fn create_listing_rejects_an_unknown_amenity() {
    let mut input = valid_create_input();
    input.amenities = vec!["client_invented".into()];
    let error = service_without_media()
        .create_listing(Uuid::new_v4(), input)
        .await
        .expect_err("refused");
    assert!(error.is_invalid_listing(), "{error}");
    assert_eq!(
        error.to_string(),
        "invalid listing: unknown amenity \"client_invented\""
    );
}

#[tokio::test]
async fn create_listing_returns_the_store_error() {
    let service = ListingService::new(Arc::new(ListingStoreStub {
        failure: Some("database failed"),
        ..ListingStoreStub::default()
    }));
    let error = service
        .create_listing(Uuid::new_v4(), valid_create_input())
        .await
        .expect_err("store error");
    assert_eq!(error.to_string(), "database failed");
}

#[derive(Default)]
struct CreatorStub {
    host_id: Mutex<Option<Uuid>>,
}

#[async_trait]
impl ListingCreator for CreatorStub {
    async fn create_listing(&self, host_id: Uuid, _: CreateListingInput) -> Result<Listing, Error> {
        *lock(&self.host_id) = Some(host_id);
        Ok(Listing {
            id: Uuid::new_v4(),
            host_id,
            ..Listing::default()
        })
    }
}

async fn post_listing(creator: Arc<CreatorStub>, host: Option<Uuid>, body: String) -> StatusCode {
    let api = Arc::new(ListingApi::new().with_creator(creator));
    create_listing(State(api), MaybeUser(host), Body::from(body))
        .await
        .status()
}

#[tokio::test]
async fn create_listing_over_http_uses_the_signed_in_host() {
    let creator = Arc::new(CreatorStub::default());
    let host_id = Uuid::new_v4();
    let body = r#"{"title":"Desert House","description":"A quiet and comfortable desert house.","address":{"line1":"1 Main","city":"Phoenix","country_code":"US","latitude":33.4,"longitude":-112.1},"type":"entire_place","property_type":"house","max_guests":4,"minimum_age_to_book":21,"bedrooms":2,"beds":2,"bathrooms":1.5,"amenities":["wifi"]}"#;
    let status = post_listing(creator.clone(), Some(host_id), body.to_owned()).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(*lock(&creator.host_id), Some(host_id));
}

#[tokio::test]
async fn create_listing_over_http_refuses_what_it_cannot_accept() {
    let host = Some(Uuid::new_v4());
    for (who, body, expected) in [
        (None, "{}".to_owned(), StatusCode::UNAUTHORIZED),
        (
            host,
            format!(r#"{{"title":"{}"}}"#, "a".repeat(2 << 20)),
            StatusCode::BAD_REQUEST,
        ),
        (
            host,
            r#"{"title":"ok","unexpected":"field"}"#.to_owned(),
            StatusCode::BAD_REQUEST,
        ),
        (host, r#"{"title":"#.to_owned(), StatusCode::BAD_REQUEST),
    ] {
        let status = post_listing(Arc::new(CreatorStub::default()), who, body).await;
        assert_eq!(status, expected);
    }
}

#[derive(Default)]
struct PublishStoreStub {
    calls: Mutex<Vec<(Uuid, Uuid)>>,
    failure: Mutex<Option<Error>>,
}

#[async_trait]
impl ListingPublishStore for PublishStoreStub {
    async fn publish(&self, user_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        lock(&self.calls).push((user_id, listing_id));
        lock(&self.failure).take().map_or(Ok(()), Err)
    }
}

struct VerifierStub {
    verified: bool,
    down: bool,
}

#[async_trait]
impl HostVerifier for VerifierStub {
    async fn current_verification_id(&self, _: Uuid) -> Result<Option<Uuid>, BoxError> {
        if self.down {
            return Err("verifier down".into());
        }
        Ok(self.verified.then(Uuid::nil))
    }
}

#[tokio::test]
async fn publishing_needs_a_current_verification() {
    let host_id = Uuid::new_v4();
    let listing_id = Uuid::new_v4();
    let verified = || {
        Some(VerifierStub {
            verified: true,
            down: false,
        })
    };
    let unverified = VerifierStub {
        verified: false,
        down: false,
    };
    let broken = VerifierStub {
        verified: false,
        down: true,
    };
    let refused = "a current ID verification is required to publish a listing";
    let cases = [
        ("verified host publishes", verified(), None, None, true),
        (
            "unverified host",
            Some(unverified),
            None,
            Some(refused),
            false,
        ),
        ("missing verifier", None, None, Some(refused), false),
        (
            "verifier failure",
            Some(broken),
            None,
            Some("check host verification: verifier down"),
            false,
        ),
        (
            "duplicate address",
            verified(),
            Some(Error::DuplicateListing),
            Some("a published listing already exists at this address"),
            true,
        ),
        (
            "store failure",
            verified(),
            Some(Error::Other("store down".into())),
            Some("store down"),
            true,
        ),
    ];
    for (name, verifier, failure, expected, published) in cases {
        let store = Arc::new(PublishStoreStub {
            failure: Mutex::new(failure),
            ..PublishStoreStub::default()
        });
        let mut service = service_without_media();
        if let Some(verifier) = verifier {
            service = service.with_publishing(store.clone(), Arc::new(verifier));
        }
        let outcome = service.publish_listing(host_id, listing_id).await;
        assert_eq!(
            outcome.err().map(|error| error.to_string()).as_deref(),
            expected,
            "{name}"
        );
        let calls = lock(&store.calls).clone();
        let wanted = if published {
            vec![(host_id, listing_id)]
        } else {
            Vec::new()
        };
        assert_eq!(calls, wanted, "{name}");
    }
}

#[tokio::test]
async fn publishing_skips_verification_when_it_is_switched_off() {
    let host_id = Uuid::new_v4();
    let listing_id = Uuid::new_v4();
    let store = Arc::new(PublishStoreStub::default());
    let unverified = VerifierStub {
        verified: false,
        down: false,
    };
    let service = service_without_media()
        .with_publishing(store.clone(), Arc::new(unverified))
        .with_host_verification_required(false);
    let outcome = service.publish_listing(host_id, listing_id).await;
    assert!(outcome.is_ok(), "{outcome:?}");
    assert_eq!(lock(&store.calls).clone(), vec![(host_id, listing_id)]);
}

struct CardStub {
    saved: Result<bool, &'static str>,
    on_hold: Result<bool, &'static str>,
}

#[async_trait]
impl HostCards for CardStub {
    async fn has_card(&self, _: Uuid) -> Result<bool, BoxError> {
        self.saved.map_err(Into::into)
    }

    async fn on_hold(&self, _: Uuid) -> Result<bool, BoxError> {
        self.on_hold.map_err(Into::into)
    }
}

#[tokio::test]
async fn publishing_needs_a_saved_card_that_works() {
    for (name, saved, on_hold, expected) in [
        ("saved card", Ok(true), Ok(false), None),
        (
            "no card",
            Ok(false),
            Ok(false),
            Some("add a card before listing a place"),
        ),
        (
            "card check failure",
            Err("billing down"),
            Ok(false),
            Some("check host card: billing down"),
        ),
        (
            "declined card",
            Ok(true),
            Ok(true),
            Some("a booking fee did not go through on your card, add your card again to publish"),
        ),
        (
            "hold check failure",
            Ok(true),
            Err("billing down"),
            Some("check host card hold: billing down"),
        ),
    ] {
        let store = Arc::new(PublishStoreStub::default());
        let verifier = VerifierStub {
            verified: true,
            down: false,
        };
        let service = service_without_media()
            .with_publishing(store.clone(), Arc::new(verifier))
            .with_card_requirement(Arc::new(CardStub { saved, on_hold }));
        let outcome = service
            .publish_listing(Uuid::new_v4(), Uuid::new_v4())
            .await;
        assert_eq!(
            outcome.err().map(|error| error.to_string()).as_deref(),
            expected,
            "{name}"
        );
        assert_eq!(
            lock(&store.calls).len(),
            usize::from(expected.is_none()),
            "{name}"
        );
    }
}

struct PropertySystemStub(Result<bool, &'static str>);

#[async_trait]
impl HostPms for PropertySystemStub {
    async fn connected(&self, _: Uuid) -> Result<bool, BoxError> {
        self.0.map_err(Into::into)
    }

    async fn has_checkout_page(&self, _: Uuid) -> Result<bool, BoxError> {
        Ok(false)
    }
}

#[tokio::test]
async fn publishing_needs_a_connected_property_system() {
    for (system, expected) in [
        (Ok(true), None),
        (
            Ok(false),
            Some("connect your property system before listing a place"),
        ),
        (
            Err("systems down"),
            Some("check property system: systems down"),
        ),
    ] {
        let store = Arc::new(PublishStoreStub::default());
        let verifier = VerifierStub {
            verified: true,
            down: false,
        };
        let service = service_without_media()
            .with_publishing(store.clone(), Arc::new(verifier))
            .with_property_system_requirement(Arc::new(PropertySystemStub(system)))
            .with_card_requirement(Arc::new(CardStub {
                saved: Ok(true),
                on_hold: Ok(false),
            }));
        let outcome = service
            .publish_listing(Uuid::new_v4(), Uuid::new_v4())
            .await;
        assert_eq!(
            outcome.err().map(|error| error.to_string()).as_deref(),
            expected
        );
        assert_eq!(lock(&store.calls).len(), usize::from(expected.is_none()));
    }
}

#[tokio::test]
async fn a_place_added_by_hand_needs_a_property_system_and_a_card() {
    let body = serde_json::json!({
        "title": "Desert House",
        "description": "A quiet and comfortable desert house.",
        "address": {
            "line1": "1 Main", "city": "Phoenix", "country_code": "US",
            "latitude": 33.4, "longitude": -112.1
        },
        "type": "entire_place", "property_type": "house", "max_guests": 4,
        "minimum_age_to_book": 21, "bedrooms": 2, "beds": 2, "bathrooms": 1.5
    })
    .to_string();
    for (system, card, expected) in [
        (Ok(true), Ok(true), StatusCode::CREATED),
        (Ok(false), Ok(true), StatusCode::FORBIDDEN),
        (Ok(true), Ok(false), StatusCode::FORBIDDEN),
        (
            Ok(true),
            Err("billing down"),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        let store = Arc::new(ListingStoreStub::default());
        let service = ListingService::new(store.clone())
            .with_property_system_requirement(Arc::new(PropertySystemStub(system)))
            .with_card_requirement(Arc::new(CardStub {
                saved: card,
                on_hold: Ok(true),
            }));
        let api = Arc::new(ListingApi::new().with_creator(Arc::new(service)));
        let response = create_listing(
            State(api),
            MaybeUser(Some(Uuid::new_v4())),
            Body::from(body.clone()),
        )
        .await;
        assert_eq!(response.status(), expected);
        assert_eq!(
            lock(&store.saved).is_some(),
            expected == StatusCode::CREATED
        );
    }
}

struct PublisherStub(Mutex<Option<Error>>);

#[async_trait]
impl ListingPublisher for PublisherStub {
    async fn publish_listing(&self, _: Uuid, _: Uuid) -> Result<(), Error> {
        lock(&self.0).take().map_or(Ok(()), Err)
    }
}

async fn publish_status(error: Option<Error>, host: Option<Uuid>, listing_id: &str) -> StatusCode {
    let api =
        Arc::new(ListingApi::new().with_publisher(Arc::new(PublisherStub(Mutex::new(error)))));
    let params = [("listing_id".to_owned(), listing_id.to_owned())].into();
    publish_listing(State(api), MaybeUser(host), Path(params))
        .await
        .status()
}

#[tokio::test]
async fn a_card_refusal_over_http_carries_a_code_the_app_can_act_on() {
    for (error, code) in [
        (Error::CardRequired, "card_required"),
        (Error::CardDeclined, "card_declined"),
    ] {
        let message = error.to_string();
        let publisher = PublisherStub(Mutex::new(Some(error)));
        let api = Arc::new(ListingApi::new().with_publisher(Arc::new(publisher)));
        let params = [("listing_id".to_owned(), Uuid::new_v4().to_string())].into();
        let response =
            publish_listing(State(api), MaybeUser(Some(Uuid::new_v4())), Path(params)).await;
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        let body: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
        assert_eq!(body, serde_json::json!({ "code": code, "error": message }));
    }
}

#[tokio::test]
async fn publishing_over_http_maps_each_outcome_to_a_status() {
    let host = Some(Uuid::new_v4());
    let id = Uuid::new_v4().to_string();
    for (error, expected) in [
        (None, StatusCode::OK),
        (Some(Error::ListingNotFound), StatusCode::NOT_FOUND),
        (Some(Error::NotListingOwner), StatusCode::FORBIDDEN),
        (Some(Error::VerificationRequired), StatusCode::FORBIDDEN),
        (Some(Error::CardRequired), StatusCode::FORBIDDEN),
        (Some(Error::CardDeclined), StatusCode::FORBIDDEN),
        (Some(Error::PropertySystemRequired), StatusCode::FORBIDDEN),
        (Some(Error::DuplicateListing), StatusCode::CONFLICT),
        (
            Some(Error::Other("boom".into())),
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        assert_eq!(publish_status(error, host, &id).await, expected);
    }
    assert_eq!(
        publish_status(None, None, &id).await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        publish_status(None, host, "not-a-uuid").await,
        StatusCode::NOT_FOUND
    );
}

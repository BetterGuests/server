use axum::body::Body;
use axum::extract::{Path, State as Shared};
use axum::routing::{delete, get, post};

use chrono::{TimeDelta, Utc};

use super::*;
use crate::listings::{HostPms, ListingService, PostgresListingStore};
use crate::testing;
use crate::web::MaybeUser;

struct ImporterStub(fn() -> Error);

#[async_trait]
impl Importer for ImporterStub {
    async fn preview(
        &self,
        _: Uuid,
        _: &ProviderName,
        _: &Credentials,
    ) -> Result<Vec<Candidate>, Error> {
        Err((self.0)())
    }

    async fn import(
        &self,
        _: Uuid,
        _: &ProviderName,
        _: &Credentials,
        _: &Selection,
    ) -> Result<Vec<Outcome>, Error> {
        Ok(vec![])
    }

    fn photo_progress(&self, _: Uuid) -> Vec<PhotoProgress> {
        vec![PhotoProgress {
            listing_id: Uuid::nil(),
            total: 3,
            saved: 1,
            done: false,
        }]
    }
}

async fn answered(response: Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

fn api(refusal: fn() -> Error) -> Shared<Arc<PmsApi>> {
    Shared(Arc::new(PmsApi::new(Arc::new(ImporterStub(refusal)))))
}

#[tokio::test]
async fn requests_are_checked_the_way_the_previous_server_checked_them() {
    let user = MaybeUser(Some(Uuid::new_v4()));
    let unsigned = preview(
        api(|| Error::ProviderBusy),
        MaybeUser(None),
        Body::from("{}"),
    )
    .await;
    assert_eq!(
        answered(unsigned).await,
        (401, "{\"error\":\"authentication required\"}\n".to_owned())
    );
    for body in [
        "{\"unknown\":1}",
        "{} {}",
        "[]",
        "{\"answers\":{\"1\":[]}}",
        "{\"answers\":{\"1\":{\"x\":1}}}",
    ] {
        let refused = import_properties(api(|| Error::ProviderBusy), user, Body::from(body)).await;
        assert_eq!(
            answered(refused).await,
            (400, "{\"error\":\"invalid JSON request\"}\n".to_owned()),
            "{body}"
        );
    }
    let accepted = import_properties(
        api(|| Error::ProviderBusy),
        user,
        Body::from(r#"{"property_ids":[null],"answers":{"1":null},"secret":null}"#),
    )
    .await;
    assert_eq!(
        answered(accepted).await,
        (200, "{\"results\":[]}\n".to_owned())
    );
    let off = authorize(api(|| Error::ProviderBusy), user, Body::from("{}")).await;
    assert_eq!(
        answered(off).await,
        (
            400,
            "{\"error\":\"that property system is not supported\"}\n".to_owned()
        )
    );
    let listed = providers(api(|| Error::ProviderBusy), user).await;
    assert_eq!(
        answered(listed).await,
        (
            200,
            "{\"connected\":false,\"personal_token\":[],\"sign_in\":[],\"token_saved\":[]}\n"
                .to_owned()
        )
    );
}

#[tokio::test]
async fn failures_keep_their_status_and_hide_the_detail() {
    type Refusal = fn() -> Error;
    let cases: [(Refusal, u16, &str); 3] = [
        (
            || {
                Error::Context(
                    "read lodgify properties".to_owned(),
                    Box::new(Error::ProviderFailed(": status 500".to_owned())),
                )
            },
            502,
            "we could not read from that system, try again",
        ),
        (
            || Error::SignInExpired,
            422,
            "that sign in ran out, connect again",
        ),
        (
            || Error::Other("broken".into()),
            500,
            "could not import your places",
        ),
    ];
    for (refusal, status, message) in cases {
        let response = preview(
            api(refusal),
            MaybeUser(Some(Uuid::new_v4())),
            Body::from("{}"),
        )
        .await;
        assert_eq!(
            answered(response).await,
            (status, format!("{{\"error\":\"{message}\"}}\n"))
        );
    }
}

#[tokio::test]
async fn only_a_system_with_a_checkout_page_counts_as_connected() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool);

    store.record(host, &ProviderName::LODGIFY).await.unwrap();
    assert!(!store.connected(host).await.unwrap());
    assert!(!store.has_checkout_page(Uuid::new_v4()).await.unwrap());
    store.record(host, &ProviderName::HOSPITABLE).await.unwrap();
    store.record(host, &ProviderName::HOSPITABLE).await.unwrap();

    assert!(store.connected(host).await.unwrap());
    assert!(!store.connected(Uuid::new_v4()).await.unwrap());
}

#[tokio::test]
async fn the_handlers_mount_as_routes() {
    let state = Arc::new(PmsApi::new(Arc::new(ImporterStub(|| Error::ProviderBusy))));

    let _: Router = Router::new()
        .route("/providers", get(providers))
        .route("/authorize", post(authorize))
        .route("/connect", post(connect))
        .route("/preview", post(preview))
        .route("/import", post(import_properties))
        .route("/photos", get(photo_progress))
        .route("/connections", get(connections))
        .route("/connections/{provider}", delete(disconnect))
        .with_state(state);
}

#[derive(Default)]
struct BookStub {
    disconnected: Mutex<Vec<(Uuid, String)>>,
}

#[async_trait]
impl ConnectionBook for BookStub {
    async fn list(&self, _: Uuid) -> Result<Vec<Connection>, Error> {
        Ok(vec![Connection {
            provider: "lodgify".to_owned(),
            connected_at: chrono::DateTime::from_timestamp(1_765_584_000, 0).unwrap(),
            last_imported_at: None,
        }])
    }

    async fn disconnect(&self, host_id: Uuid, provider: &ProviderName) -> Result<(), Error> {
        self.disconnected
            .lock()
            .unwrap()
            .push((host_id, provider.as_str().to_owned()));
        Ok(())
    }
}

#[tokio::test]
async fn hosts_see_and_disconnect_their_property_systems() {
    let book = Arc::new(BookStub::default());
    let state = Shared(Arc::new(
        PmsApi::new(Arc::new(ImporterStub(|| Error::ProviderBusy)))
            .with_connection_book(book.clone()),
    ));
    let host = Uuid::new_v4();

    let unsigned = connections(state.clone(), MaybeUser(None)).await;
    assert_eq!(answered(unsigned).await.0, 401);
    let listed = connections(state.clone(), MaybeUser(Some(host))).await;
    assert_eq!(
        answered(listed).await,
        (
            200,
            "{\"connections\":[{\"connected_at\":\"2025-12-13T00:00:00Z\",\"last_imported_at\":null,\"provider\":\"lodgify\"}]}\n"
                .to_owned()
        )
    );

    let unsigned = disconnect(state.clone(), MaybeUser(None), Path("lodgify".to_owned())).await;
    assert_eq!(answered(unsigned).await.0, 401);
    assert!(book.disconnected.lock().unwrap().is_empty());
    let disconnected = disconnect(state, MaybeUser(Some(host)), Path("lodgify".to_owned())).await;
    assert_eq!(answered(disconnected).await.0, 204);
    assert_eq!(
        *book.disconnected.lock().unwrap(),
        vec![(host, "lodgify".to_owned())]
    );
}

#[tokio::test]
async fn only_a_signed_in_host_can_follow_photo_copying() {
    let unsigned = photo_progress(api(|| Error::ProviderBusy), MaybeUser(None)).await;
    assert_eq!(answered(unsigned).await.0, 401);
    let followed =
        photo_progress(api(|| Error::ProviderBusy), MaybeUser(Some(Uuid::new_v4()))).await;
    assert_eq!(
        answered(followed).await,
        (
            200,
            "{\"photos\":[{\"done\":false,\"listing_id\":\"00000000-0000-0000-0000-000000000000\",\"saved\":1,\"total\":3}]}\n"
                .to_owned()
        )
    );
}

#[tokio::test]
async fn without_a_store_hosts_have_no_property_systems() {
    let listed = connections(api(|| Error::ProviderBusy), MaybeUser(Some(Uuid::new_v4()))).await;
    assert_eq!(
        answered(listed).await,
        (200, "{\"connections\":[]}\n".to_owned())
    );
}

#[tokio::test]
async fn disconnecting_a_system_keeps_other_hosts_and_systems() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let other = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool);
    store.record(host, &ProviderName::LODGIFY).await.unwrap();
    store.record(host, &ProviderName::HOSTAWAY).await.unwrap();
    store.record(other, &ProviderName::LODGIFY).await.unwrap();

    store.imported(host, &ProviderName::LODGIFY).await.unwrap();
    let listed = store.list(host).await.unwrap();
    assert_eq!(listed.len(), 2);
    let lodgify = listed
        .iter()
        .find(|found| found.provider == "lodgify")
        .unwrap();
    assert!(lodgify.last_imported_at.is_some());
    let hostaway = listed
        .iter()
        .find(|found| found.provider == "hostaway")
        .unwrap();
    assert!(hostaway.last_imported_at.is_none());

    store
        .disconnect(host, &ProviderName::LODGIFY)
        .await
        .unwrap();
    store
        .disconnect(host, &ProviderName::LODGIFY)
        .await
        .unwrap();
    let left: Vec<String> = store
        .list(host)
        .await
        .unwrap()
        .into_iter()
        .map(|found| found.provider)
        .collect();
    assert_eq!(left, vec!["hostaway".to_owned()]);
    assert_eq!(store.list(other).await.unwrap().len(), 1);
    assert!(!store.connected(host).await.unwrap());
}

#[tokio::test]
async fn disconnecting_deletes_the_kept_sign_in_of_that_host_only() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let other = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool);
    let hospitable = ProviderName::HOSPITABLE;
    let tokens = SealedTokens {
        sealed: "sealed".to_owned(),
        access_expires_at: None,
    };
    for account in [host, other] {
        store.record(account, &hospitable).await.unwrap();
        store.keep(account, &hospitable, &tokens).await.unwrap();
    }

    store
        .disconnect(host, &ProviderName::LODGIFY)
        .await
        .unwrap();
    assert!(store.kept(host, &hospitable).await.unwrap().is_some());

    store.disconnect(host, &hospitable).await.unwrap();
    assert_eq!(store.kept(host, &hospitable).await.unwrap(), None);
    assert!(store.list(host).await.unwrap().is_empty());
    assert!(store.kept(other, &hospitable).await.unwrap().is_some());
}

#[tokio::test]
async fn a_kept_sign_in_is_replaced_only_by_the_generation_it_was_read_at_and_only_its_host_sees_it()
 {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool);
    let expires = Utc::now() + TimeDelta::hours(12);
    let first = SealedTokens {
        sealed: "sealed-one".to_owned(),
        access_expires_at: Some(expires),
    };
    let second = SealedTokens {
        sealed: "sealed-two".to_owned(),
        access_expires_at: None,
    };

    assert_eq!(
        store.kept(host, &ProviderName::HOSPITABLE).await.unwrap(),
        None
    );
    store
        .keep(host, &ProviderName::HOSPITABLE, &first)
        .await
        .unwrap();
    let kept = store
        .kept(host, &ProviderName::HOSPITABLE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(kept.tokens.sealed, "sealed-one");
    assert_eq!(
        kept.tokens
            .access_expires_at
            .map(|at| at.timestamp_micros()),
        Some(expires.timestamp_micros())
    );
    assert!(
        store
            .replace(host, &ProviderName::HOSPITABLE, kept.generation, &second)
            .await
            .unwrap()
    );
    assert!(
        !store
            .replace(host, &ProviderName::HOSPITABLE, kept.generation, &first)
            .await
            .unwrap()
    );
    let replaced = store
        .kept(host, &ProviderName::HOSPITABLE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(replaced.tokens, second);
    assert_eq!(replaced.generation, kept.generation + 1);
    store
        .keep(host, &ProviderName::HOSPITABLE, &first)
        .await
        .unwrap();
    assert_eq!(
        store
            .kept(host, &ProviderName::HOSPITABLE)
            .await
            .unwrap()
            .unwrap()
            .generation,
        kept.generation + 2
    );
    assert_eq!(
        store
            .kept(Uuid::new_v4(), &ProviderName::HOSPITABLE)
            .await
            .unwrap(),
        None
    );
    assert_eq!(
        store.kept(host, &ProviderName::LODGIFY).await.unwrap(),
        None
    );
}

fn street_property(id: &str, title: &str, street: &str) -> Property {
    Property {
        id: id.to_owned(),
        title: title.to_owned(),
        description: "A quiet cabin with a wide porch and a fire pit.".to_owned(),
        address: Address {
            line1: street.to_owned(),
            city: "Bend".to_owned(),
            country_code: "US".to_owned(),
            latitude: 44.05,
            longitude: -121.31,
            ..Address::default()
        },
        property_type: PropertyType::CABIN,
        max_guests: 4,
        bedrooms: 2,
        beds: 3,
        bathrooms: 1.5,
        ..Property::default()
    }
}

#[tokio::test]
async fn imported_and_earlier_listings_are_linked_and_readable_without_a_session() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let listings = Arc::new(PostgresListingStore::new(pool.clone()));
    let writer = Arc::new(ListingService::new(listings.clone()));
    let links = Arc::new(PostgresConnectionStore::new(pool.clone()));
    let earlier = street_property(
        "h-earlier",
        "Earlier cabin",
        &format!("1 Pine Road {}", testing::unique_street_code()),
    );
    let fresh = street_property(
        "h-fresh",
        "Fresh cabin",
        &format!("2 Pine Road {}", testing::unique_street_code()),
    );
    let earlier_listing = writer
        .create_listing(
            host,
            CreateListingInput {
                title: earlier.title.clone(),
                description: earlier.description.clone(),
                address: earlier.address.clone(),
                listing_type: ListingType::ENTIRE_PLACE,
                property_type: PropertyType::CABIN,
                max_guests: 4,
                minimum_age_to_book: 18,
                bedrooms: 2,
                beds: 3,
                bathrooms: 1.5,
                ..CreateListingInput::default()
            },
        )
        .await
        .unwrap()
        .id;
    assert_eq!(links.property_for(earlier_listing).await.unwrap(), None);
    let service = ImportService::new(
        HashMap::from([(
            ProviderName::HOSPITABLE,
            Arc::new(SourceStub(vec![earlier, fresh])) as Arc<dyn Source>,
        )]),
        listings,
        writer,
        Arc::new(FetcherStub::default()),
    )
    .with_links(links.clone())
    .with_background(|_| {});

    let candidates = service
        .preview(host, &ProviderName::HOSPITABLE, &secret("token"))
        .await
        .unwrap();
    assert_eq!(candidates[0].state, State::AlreadyAdded);
    assert_eq!(
        links.property_for(earlier_listing).await.unwrap(),
        Some(LinkedProperty {
            host_id: host,
            provider: ProviderName::HOSPITABLE,
            property_id: "h-earlier".to_owned(),
        })
    );
    let outcomes = service
        .import(
            host,
            &ProviderName::HOSPITABLE,
            &secret("token"),
            &Selection {
                property_ids: vec!["h-fresh".to_owned()],
                answers: HashMap::new(),
            },
        )
        .await
        .unwrap();

    assert_eq!(outcomes[0].state, State::Imported);
    let fresh_listing = outcomes[0].listing_id.unwrap();
    assert_eq!(
        links.property_for(fresh_listing).await.unwrap(),
        Some(LinkedProperty {
            host_id: host,
            provider: ProviderName::HOSPITABLE,
            property_id: "h-fresh".to_owned(),
        })
    );
    let stranger = testing::signed_up_account(&pool).await;
    links
        .link(
            stranger,
            &ProviderName::HOSPITABLE,
            &[Link {
                listing_id: fresh_listing,
                property_id: "taken-over".to_owned(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        links
            .property_for(fresh_listing)
            .await
            .unwrap()
            .unwrap()
            .host_id,
        host
    );
    links
        .link(
            host,
            &ProviderName::HOSPITABLE,
            &[Link {
                listing_id: earlier_listing,
                property_id: "h-other".to_owned(),
            }],
        )
        .await
        .unwrap();
    assert_eq!(
        links
            .property_for(earlier_listing)
            .await
            .unwrap()
            .unwrap()
            .property_id,
        "h-earlier"
    );
}

#[tokio::test]
async fn a_dead_sign_in_is_forgotten_only_at_the_generation_it_was_read_and_only_by_its_host() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let stranger = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool);
    let tokens = SealedTokens {
        sealed: "sealed".to_owned(),
        access_expires_at: None,
    };
    store
        .keep(host, &ProviderName::HOSPITABLE, &tokens)
        .await
        .unwrap();
    let kept = store
        .kept(host, &ProviderName::HOSPITABLE)
        .await
        .unwrap()
        .unwrap();

    store
        .forget(host, &ProviderName::HOSPITABLE, kept.generation + 1)
        .await
        .unwrap();
    store
        .forget(stranger, &ProviderName::HOSPITABLE, kept.generation)
        .await
        .unwrap();
    assert!(
        store
            .kept(host, &ProviderName::HOSPITABLE)
            .await
            .unwrap()
            .is_some()
    );

    store
        .forget(host, &ProviderName::HOSPITABLE, kept.generation)
        .await
        .unwrap();
    assert_eq!(
        store.kept(host, &ProviderName::HOSPITABLE).await.unwrap(),
        None
    );
}

#[tokio::test]
async fn only_hospitable_sign_ins_and_links_can_be_stored() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let store = PostgresConnectionStore::new(pool.clone());
    let tokens = SealedTokens {
        sealed: "sealed".to_owned(),
        access_expires_at: None,
    };

    assert!(
        store
            .keep(host, &ProviderName::LODGIFY, &tokens)
            .await
            .is_err()
    );
    let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool)))
        .create_listing(
            host,
            CreateListingInput {
                title: "Owner cabin".to_owned(),
                description: "A quiet cabin with a wide porch and a fire pit.".to_owned(),
                address: Address {
                    line1: format!("4 Pine Road {}", testing::unique_street_code()),
                    city: "Bend".to_owned(),
                    country_code: "US".to_owned(),
                    latitude: 44.05,
                    longitude: -121.31,
                    ..Address::default()
                },
                listing_type: ListingType::ENTIRE_PLACE,
                property_type: PropertyType::CABIN,
                max_guests: 4,
                minimum_age_to_book: 18,
                bedrooms: 2,
                beds: 3,
                bathrooms: 1.5,
                ..CreateListingInput::default()
            },
        )
        .await
        .unwrap()
        .id;
    assert!(
        store
            .link(
                host,
                &ProviderName::LODGIFY,
                &[Link {
                    listing_id: listing,
                    property_id: "o-1".to_owned(),
                }],
            )
            .await
            .is_err()
    );
    assert_eq!(store.property_for(listing).await.unwrap(), None);
}

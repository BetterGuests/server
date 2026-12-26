use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use serde_json::{Value, json};

use super::super::hospitable::{
    answered, connected_at_repull, hospitable_listing, importer_on, state_of,
};
use super::*;
use crate::third_party_integrations::pms::{
    ConnectionBook, PostgresConnectionStore, PropertyLinks, State as Arrival,
};
use crate::third_party_integrations::repull::fake_repull::FakePlace;
use crate::web::MaybeUser;

struct Hosting {
    fake: FakeRepull,
    pool: PgPool,
    admin: PgPool,
    host_id: Uuid,
    store: PostgresStore,
    connections: PostgresConnectionStore,
    api: Arc<ConnectService>,
}

impl Hosting {
    async fn start(listings: Vec<(FakePlace, Value)>) -> Option<Self> {
        Self::waiting(listings, 0, Duration::ZERO).await
    }

    async fn waiting(
        listings: Vec<(FakePlace, Value)>,
        reads_before_done: usize,
        longest_wait: Duration,
    ) -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let host_id = testing::signed_up_account(&pool).await;
        let fake = FakeRepull::start().await;
        {
            let mut world = fake.world();
            world.first_place_id = unused_place_id();
            world.hospitable_listings = listings;
            world.import_reads_before_done = reads_before_done;
        }
        let hosts = host_id.to_string();
        let settings = lookup("true", KEY, &hosts, &fake.url);
        let link = Arc::new(Link::from_lookup(settings, &pool).unwrap());
        let api = importer_on(&pool, link).with_import_wait(longest_wait, Duration::from_millis(5));
        Some(Self {
            store: PostgresStore::new(pool.clone()),
            connections: PostgresConnectionStore::new(pool.clone()),
            api: Arc::new(api),
            fake,
            pool,
            admin,
            host_id,
        })
    }

    async fn connect(&self, provider: &'static str) -> ConnectReturn {
        self.api
            .start(self.host_id, provider)
            .await
            .expect("open Repull's connect page");
        let connection_id = connected_at_repull(&self.fake, provider);
        self.returned(provider, connection_id)
    }

    fn returned(&self, provider: &str, connection_id: String) -> ConnectReturn {
        ConnectReturn {
            provider: provider.to_owned(),
            status: "connected".to_owned(),
            connection_id,
            state: state_of(&self.fake),
        }
    }

    async fn bring_in(&self) -> BroughtIn {
        let returned = self.connect("hospitable").await;
        self.api
            .finish(self.host_id, &returned)
            .await
            .expect("bring in the places")
    }

    async fn drafts(&self) -> Vec<(Uuid, String, String, Option<i32>, i32, i32)> {
        sqlx::query_as(
            "SELECT id, title, status, nightly_price_cents, max_guests, beds
             FROM app.listings WHERE host_id = $1 ORDER BY created_at",
        )
        .bind(self.host_id)
        .fetch_all(&self.admin)
        .await
        .expect("read the host's listings")
    }

    fn first_place_id(&self) -> i64 {
        self.fake.world().first_place_id
    }
}

fn without_description() -> (FakePlace, Value) {
    let (place, mut sheet) = hospitable_listing("Loft", "USD");
    sheet["content"] = json!(null);
    (place, sheet)
}

async fn brings_its_places_in_as_drafts_linked_to_repull(provider: &'static str) {
    let Some(hosting) = Hosting::start(vec![
        hospitable_listing("Cabin", "USD"),
        without_description(),
    ])
    .await
    else {
        return;
    };
    let elsewhere = client_of(&hosting.fake)
        .create_listing(&cabin())
        .await
        .unwrap();

    let returned = hosting.connect(provider).await;
    let body = json!({
        "provider": returned.provider,
        "status": returned.status,
        "connection_id": returned.connection_id,
        "state": returned.state,
    });

    let response = finish_connect(
        State(hosting.api.clone()),
        MaybeUser(Some(hosting.host_id)),
        Body::from(body.to_string()),
    )
    .await;

    let (status, body) = answered(response).await;
    assert_eq!(status, 200, "{body}");
    let place_id = elsewhere + 1;
    let drafts = hosting.drafts().await;
    assert_eq!(drafts.len(), 1);
    let (listing_id, title, state, price, guests, beds) = drafts[0].clone();
    assert_eq!(
        (title.as_str(), state.as_str(), price, guests, beds),
        ("Cabin by the Lake", "draft", Some(18_900), 5, 3)
    );
    assert_eq!(
        body,
        json!({
            "results": [
                {
                    "id": place_id.to_string(),
                    "title": "Cabin by the Lake",
                    "city": "Bend",
                    "state": "imported",
                    "listing_id": listing_id,
                    "photos_queued": 2,
                    "price_set": true
                },
                {
                    "id": (place_id + 1).to_string(),
                    "title": "Loft by the Lake",
                    "city": "Bend",
                    "state": "needs_details",
                    "photos_queued": 0,
                    "price_set": false,
                    "message": "Missing a description"
                }
            ],
            "webhook_url": null,
            "importing": false
        })
    );
    assert_eq!(
        hosting.store.place_of(listing_id).await.unwrap(),
        Some(LinkedPlace {
            host_id: hosting.host_id,
            place_id
        })
    );
    assert_eq!(
        hosting.store.linked_places(hosting.host_id).await.unwrap(),
        [place_id]
    );
    assert_eq!(
        hosting.connections.property_for(listing_id).await.unwrap(),
        None
    );
    let recorded = hosting.connections.list(hosting.host_id).await.unwrap();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].provider, provider);
    assert!(recorded[0].last_imported_at.is_some());
    let connected: bool =
        sqlx::query_scalar("SELECT connected FROM app.repull_places WHERE listing_id = $1")
            .bind(listing_id)
            .fetch_one(&hosting.admin)
            .await
            .unwrap();
    assert!(connected);
}

#[tokio::test]
async fn a_hospitable_sign_in_brings_its_places_in() {
    brings_its_places_in_as_drafts_linked_to_repull("hospitable").await;
}

#[tokio::test]
async fn a_guesty_sign_in_brings_its_places_in() {
    brings_its_places_in_as_drafts_linked_to_repull("guesty").await;
}

#[tokio::test]
async fn an_older_connection_is_only_opened_again_by_the_host_whose_places_it_holds() {
    let Some(hosting) = Hosting::start(vec![hospitable_listing("Cabin", "USD")]).await else {
        return;
    };
    let mut returned = hosting.connect("guesty").await;
    hosting.fake.world().connections[0].created_at -= chrono::TimeDelta::hours(2);

    let refused = hosting.api.finish(hosting.host_id, &returned).await;

    assert!(matches!(refused, Err(Error::NotThisSignIn)));
    assert!(hosting.drafts().await.is_empty());
    hosting.fake.world().connections[0].created_at = Utc::now();
    let first = hosting
        .api
        .finish(hosting.host_id, &returned)
        .await
        .unwrap();
    assert_eq!(first.results[0].state, Arrival::Imported);
    hosting.fake.world().connections[0].created_at -= chrono::TimeDelta::hours(2);
    hosting.api.start(hosting.host_id, "guesty").await.unwrap();
    returned.state = state_of(&hosting.fake);
    let again = hosting
        .api
        .finish(hosting.host_id, &returned)
        .await
        .unwrap();
    assert_eq!(again.results[0].state, Arrival::AlreadyAdded);
    assert_eq!(hosting.drafts().await.len(), 1);
}

#[tokio::test]
async fn connecting_again_brings_in_no_place_twice() {
    let Some(hosting) = Hosting::start(vec![hospitable_listing("Cabin", "USD")]).await else {
        return;
    };
    let first = hosting.bring_in().await;
    assert_eq!(first.results[0].state, Arrival::Imported);

    let again = hosting.bring_in().await;

    assert_eq!(again.results.len(), 1);
    assert_eq!(again.results[0].state, Arrival::AlreadyAdded);
    assert_eq!(again.results[0].listing_id, None);
    assert_eq!(hosting.drafts().await.len(), 1);
    assert_eq!(
        hosting
            .store
            .linked_places(hosting.host_id)
            .await
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_place_already_linked_to_one_of_the_hosts_listings_is_not_drafted_again() {
    let Some(hosting) = Hosting::start(vec![hospitable_listing("Cabin", "USD")]).await else {
        return;
    };
    let renamed = listing(&hosting.pool, hosting.host_id, "Renamed Cabin").await;
    let place_id = hosting.first_place_id();
    hosting
        .store
        .link_place(hosting.host_id, renamed, place_id, true)
        .await
        .unwrap();

    let imported = hosting.bring_in().await;

    assert_eq!(imported.results.len(), 1);
    assert_eq!(imported.results[0].id, place_id.to_string());
    assert_eq!(imported.results[0].state, Arrival::AlreadyAdded);
    assert_eq!(hosting.drafts().await.len(), 1);
}

#[tokio::test]
async fn a_place_priced_in_another_currency_is_left_out_with_a_reason() {
    let Some(hosting) = Hosting::start(vec![hospitable_listing("Chalet", "EUR")]).await else {
        return;
    };

    let imported = hosting.bring_in().await;

    assert_eq!(imported.results.len(), 1);
    assert_eq!(imported.results[0].state, Arrival::Failed);
    assert_eq!(
        imported.results[0].message,
        "Only places priced in US dollars can come in for now"
    );
    assert!(hosting.drafts().await.is_empty());
    assert!(
        hosting
            .store
            .linked_places(hosting.host_id)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_short_import_is_waited_for() {
    let Some(hosting) = Hosting::waiting(
        vec![hospitable_listing("Cabin", "USD")],
        2,
        Duration::from_secs(5),
    )
    .await
    else {
        return;
    };

    let imported = hosting.bring_in().await;

    assert!(!imported.importing);
    assert_eq!(imported.results.len(), 1);
    assert_eq!(imported.results[0].state, Arrival::Imported);
}

#[tokio::test]
async fn a_long_import_is_reported_as_still_running_and_the_connection_is_kept() {
    let Some(hosting) = Hosting::waiting(
        vec![hospitable_listing("Cabin", "USD")],
        usize::MAX,
        Duration::from_millis(30),
    )
    .await
    else {
        return;
    };

    let imported = hosting.bring_in().await;

    assert!(imported.importing);
    assert!(imported.results.is_empty());
    assert!(hosting.drafts().await.is_empty());
    let recorded = hosting.connections.list(hosting.host_id).await.unwrap();
    assert_eq!(recorded.len(), 1);
    assert!(recorded[0].last_imported_at.is_none());
}

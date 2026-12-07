use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use super::fakes::FakeCharger;
use crate::listings::{
    Address, Amenity, CreateListingInput, FeaturedReader, ListingService, ListingType,
    PostgresListingStore, PropertyType, PublicListing, PublishedListingSearcher, SearchFilter,
};
use crate::testing;

struct Environment {
    pool: PgPool,
    admin: PgPool,
    host: Uuid,
    run: String,
}

async fn environment() -> Option<Environment> {
    let pool = testing::pool().await?;
    let admin = testing::superuser_pool().await?;
    let host = testing::signed_up_account(&pool).await;
    Some(Environment {
        pool,
        admin,
        host,
        run: testing::unique_street_code(),
    })
}

impl Environment {
    async fn published_listing(&self, title: &str) -> Uuid {
        let created = ListingService::new(Arc::new(PostgresListingStore::new(self.pool.clone())))
            .create_listing(
                self.host,
                CreateListingInput {
                    title: format!("{title} {}", self.run),
                    description: "A listing used by the boost integration test.".to_owned(),
                    address: Address {
                        line1: format!("{title} Way {}", self.run),
                        city: "Boostville".to_owned(),
                        region: "Tennessee".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 35.9,
                        longitude: -83.6,
                        ..Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::CABIN,
                    max_guests: 4,
                    minimum_age_to_book: 21,
                    bedrooms: 1,
                    beds: 1,
                    bathrooms: 1.0,
                    amenities: vec![Amenity::WIFI],
                    ..CreateListingInput::default()
                },
            )
            .await
            .expect("create listing");
        sqlx::query(
            "UPDATE app.listings SET status = 'published', nightly_price_cents = 15000, published_at = now() WHERE id = $1",
        )
        .bind(created.id)
        .execute(&self.admin)
        .await
        .expect("publish listing");
        created.id
    }

    fn service(&self) -> Service {
        Service::new(
            Arc::new(PostgresStore::new(self.pool.clone())),
            FakeCharger::with_card(),
        )
    }

    async fn end_boosts(&self) {
        sqlx::query("UPDATE app.listing_boosts SET status = 'ended' WHERE host_id = $1")
            .bind(self.host)
            .execute(&self.admin)
            .await
            .expect("end test boosts");
    }
}

fn contains(found: &[PublicListing], id: Uuid) -> bool {
    found.iter().any(|listing| listing.id == id)
}

#[tokio::test]
async fn boosted_listings_lead_search_and_fill_featured_rows() {
    let Some(env) = environment().await else {
        return;
    };
    let plain = env.published_listing("Plain").await;
    let spotlight = env.published_listing("Spotlight").await;
    let premier = env.published_listing("Premier").await;
    let service = env.service();
    service
        .purchase(env.host, spotlight, "spotlight", true)
        .await
        .unwrap();
    service
        .purchase(env.host, premier, "premier", true)
        .await
        .unwrap();
    let second = service.purchase(env.host, premier, "featured", true).await;
    assert!(matches!(second, Err(Error::AlreadyBoosted)));
    let overview = service.overview(env.host).await.unwrap();
    assert_eq!(overview.boosts.len(), 2);
    let stopped = service.stop_renewing(env.host, premier).await.unwrap();
    assert!(!stopped.auto_renew && stopped.tier == "premier");
    assert!(
        service
            .resume_renewing(env.host, premier)
            .await
            .unwrap()
            .auto_renew
    );
    let missing = service.stop_renewing(env.host, plain).await;
    assert!(matches!(missing, Err(Error::NoBoost)));
    let store = PostgresStore::new(env.pool.clone());
    let duplicate = overview.boosts[0].clone();
    let duplicate = Boost {
        id: Uuid::new_v4(),
        ..duplicate
    };
    let refused = store.create(&duplicate).await;
    assert!(matches!(refused, Err(Error::AlreadyBoosted)));

    let listings = PostgresListingStore::new(env.pool.clone());
    let filter = SearchFilter {
        region: "Tennessee".to_owned(),
        guests: 1,
        ..SearchFilter::default()
    };
    let result = listings.search_published(&filter).await.unwrap();
    let place = |id: Uuid| {
        result
            .listings
            .iter()
            .position(|listing| listing.id == id)
            .unwrap_or(usize::MAX)
    };
    let sponsored = |id: Uuid| {
        result
            .listings
            .iter()
            .any(|listing| listing.id == id && listing.sponsored)
    };
    assert!(place(premier) <= place(spotlight) && place(spotlight) <= place(plain));
    assert!(sponsored(premier) && sponsored(spotlight) && !sponsored(plain));

    let home = listings.list_featured(2, 12).await.unwrap();
    assert!(contains(&home, premier) && !contains(&home, spotlight) && !contains(&home, plain));
    let saved = listings.list_featured(3, 12).await.unwrap();
    assert!(contains(&saved, premier));
    env.end_boosts().await;
}

#[tokio::test]
async fn only_the_owner_can_boost_and_expired_boosts_stop_leading() {
    let Some(env) = environment().await else {
        return;
    };
    let listing_id = env.published_listing("Owned").await;
    let other = testing::signed_up_account(&env.pool).await;
    let service = env.service();
    let stranger = service
        .purchase(other, listing_id, "spotlight", false)
        .await;
    assert!(matches!(stranger, Err(Error::NotOwner)), "{stranger:?}");
    let boost = service
        .purchase(env.host, listing_id, "spotlight", false)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE app.listing_boosts SET ends_at = now() - interval '1 minute', starts_at = now() - interval '31 days' WHERE id = $1",
    )
    .bind(boost.id)
    .execute(&env.admin)
    .await
    .unwrap();
    let featured = PostgresListingStore::new(env.pool.clone())
        .list_featured(1, 12)
        .await
        .unwrap();
    assert!(!contains(&featured, listing_id));
    service.renew().await.unwrap();
    let status: String = sqlx::query_scalar("SELECT status FROM app.listing_boosts WHERE id = $1")
        .bind(boost.id)
        .fetch_one(&env.admin)
        .await
        .unwrap();
    assert_eq!(status, STATUS_ENDED);
}

#[tokio::test]
async fn two_workers_renew_one_boost_for_one_period() {
    let Some(env) = environment().await else {
        return;
    };
    let listing_id = env.published_listing("Renewed").await;
    let store = PostgresStore::new(env.pool.clone());
    let boost = env
        .service()
        .purchase(env.host, listing_id, "featured", true)
        .await
        .unwrap();
    let ends_at = boost.ends_at + PERIOD;
    let (first, second) = tokio::join!(
        store.extend(&boost, ends_at, "pi_renewal"),
        store.extend(&boost, ends_at, "pi_renewal"),
    );
    first.unwrap();
    second.unwrap();
    store.end(&boost).await.unwrap();
    let got = store.get(env.host, boost.id).await.unwrap().unwrap();
    assert_eq!(got.periods_paid, 2);
    assert_eq!(got.status, STATUS_ACTIVE);
    env.end_boosts().await;
}

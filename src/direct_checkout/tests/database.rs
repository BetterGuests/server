use chrono::Days;
use sqlx::PgPool;

use super::*;
use crate::listings::{
    Address, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::testing;
use crate::third_party_integrations::pms::{
    ConnectionBook as _, ConnectionRecorder as _, PostgresConnectionStore,
};

struct Place {
    pool: PgPool,
    superuser: PgPool,
    host: Uuid,
    guest: Uuid,
    listing: Uuid,
}

impl Place {
    async fn published() -> Option<Self> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let host = testing::signed_up_account(&pool).await;
        let guest = testing::signed_up_account(&pool).await;
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Beach Walk".to_owned(),
                    description: "A short walk to the beach, used by the checkout tests."
                        .to_owned(),
                    address: Address {
                        line1: format!("3 Shore Road {}", testing::unique_street_code()),
                        city: "Seaside".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 45.99,
                        longitude: -123.92,
                        ..Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::HOUSE,
                    max_guests: 4,
                    minimum_age_to_book: 18,
                    bedrooms: 2,
                    beds: 2,
                    bathrooms: 1.0,
                    ..CreateListingInput::default()
                },
            )
            .await
            .expect("create listing")
            .id;
        let place = Self {
            pool,
            superuser,
            host,
            guest,
            listing,
        };
        place
            .run("UPDATE app.listings SET status = 'published' WHERE id = $1")
            .await;
        Some(place)
    }

    async fn run(&self, statement: &'static str) {
        sqlx::query(statement)
            .bind(self.listing)
            .execute(&self.superuser)
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    async fn pause(&self) {
        sqlx::query(
            "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
             VALUES ($1, $2, 'Paused by the test', 'host_cancellations')",
        )
        .bind(self.listing)
        .bind(self.host)
        .execute(&self.superuser)
        .await
        .unwrap();
    }

    async fn seen_by(&self, account: Uuid) -> Option<CheckoutListing> {
        PostgresCheckoutStore::new(self.pool.clone())
            .listing(account, self.listing)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn a_published_place_is_open_until_it_is_paused_or_hidden() {
    let Some(place) = Place::published().await else {
        return;
    };

    let open = place.seen_by(place.guest).await.unwrap();
    assert_eq!(open.host_id, place.host);
    assert!(open.open_for_booking);
    assert!(!open.time_zone.is_empty());

    place
        .run("UPDATE app.listings SET status = 'draft' WHERE id = $1")
        .await;
    assert_eq!(place.seen_by(place.guest).await, None);
    assert_eq!(place.seen_by(place.host).await, None);

    place
        .run("UPDATE app.listings SET status = 'published' WHERE id = $1")
        .await;
    assert!(place.seen_by(place.guest).await.unwrap().open_for_booking);
    place.pause().await;
    assert!(!place.seen_by(place.guest).await.unwrap().open_for_booking);
    assert_eq!(
        PostgresCheckoutStore::new(place.pool.clone())
            .listing(place.guest, Uuid::new_v4())
            .await
            .unwrap(),
        None
    );
}

#[tokio::test]
async fn a_hospitable_hosts_place_waits_until_its_calendar_is_linked() {
    let Some(place) = Place::published().await else {
        return;
    };
    let waits = async || place.seen_by(place.guest).await.unwrap().awaits_calendar;
    assert!(!waits().await);

    sqlx::query(
        "INSERT INTO app.host_pms_tokens (host_id, provider, sealed_token)
         VALUES ($1, 'hospitable', 'sealed')",
    )
    .bind(place.host)
    .execute(&place.superuser)
    .await
    .unwrap();
    assert!(waits().await);

    let links = PostgresConnectionStore::new(place.pool.clone());
    assert!(links.awaits_calendar(place.listing).await.unwrap());
    links
        .relink(
            place.host,
            &ProviderName::HOSPITABLE,
            &[Link {
                listing_id: place.listing,
                property_id: PROPERTY.to_owned(),
            }],
        )
        .await
        .unwrap();
    assert!(!waits().await);
}

#[tokio::test]
async fn disconnecting_keeps_an_unlinked_place_closed_and_leaves_open_ones_open() {
    let (Some(unlinked), Some(never_connected)) =
        (Place::published().await, Place::published().await)
    else {
        return;
    };
    let store = PostgresConnectionStore::new(unlinked.pool.clone());
    let waits = async |place: &Place| store.awaits_calendar(place.listing).await.unwrap();
    store
        .record(unlinked.host, &ProviderName::HOSPITABLE)
        .await
        .unwrap();
    assert!(waits(&unlinked).await);

    for place in [&unlinked, &never_connected] {
        store
            .disconnect(place.host, &ProviderName::HOSPITABLE)
            .await
            .unwrap();
    }
    assert!(waits(&unlinked).await);
    assert!(!waits(&never_connected).await);

    store
        .record(unlinked.host, &ProviderName::LODGIFY)
        .await
        .unwrap();
    assert!(!waits(&unlinked).await);
}

#[tokio::test]
async fn a_linked_place_is_quoted_from_the_real_tables_and_refused_once_paused() {
    let Some(place) = Place::published().await else {
        return;
    };
    let links = Arc::new(PostgresConnectionStore::new(place.pool.clone()));
    links
        .link(
            place.host,
            &ProviderName::HOSPITABLE,
            &[Link {
                listing_id: place.listing,
                property_id: PROPERTY.to_owned(),
            }],
        )
        .await
        .unwrap();
    let (address, log) = serve(|_| answer(StatusCode::OK, real_reply())).await;
    let service = CheckoutService::new(
        links,
        Arc::new(TokensStub::holding("host-token", "renewed-token")),
        Arc::new(HospitableSource::new("client", "secret").with_base_url(&address)),
        Arc::new(PostgresCheckoutStore::new(place.pool.clone())),
        Arc::new(ScreeningStub::default()),
    );
    let starts_on = Utc::now()
        .date_naive()
        .checked_add_days(Days::new(10))
        .unwrap();
    let stay = Stay {
        listing_id: place.listing,
        starts_on,
        ends_on: starts_on.checked_add_days(Days::new(3)).unwrap(),
        guests: guests(2),
    };

    let quote = service
        .quote(place.guest, stay, Purpose::PriceView)
        .await
        .unwrap();
    assert_eq!(quote.total_cents, 121322);
    assert!(matches!(
        service.quote(place.host, stay, Purpose::PriceView).await,
        Err(Error::OwnListing)
    ));

    place.pause().await;
    assert!(matches!(
        service.quote(place.guest, stay, Purpose::PriceView).await,
        Err(Error::ListingPaused)
    ));
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn reserved_and_blocked_nights_count_as_taken_but_neighbouring_nights_do_not() {
    let Some(place) = Place::published().await else {
        return;
    };
    let store = PostgresCheckoutStore::new(place.pool.clone());
    let starts_on = Utc::now()
        .date_naive()
        .checked_add_days(Days::new(30))
        .unwrap();
    let night = |offset: u64| starts_on.checked_add_days(Days::new(offset)).unwrap();
    sqlx::query(
        "INSERT INTO app.listing_calendar_blocks (id, listing_id, host_id, starts_on, ends_on)
         VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(Uuid::new_v4())
    .bind(place.listing)
    .bind(place.host)
    .bind(night(3))
    .bind(night(5))
    .execute(&place.superuser)
    .await
    .unwrap();

    let taken = |from: u64, to: u64| store.dates_taken(place.listing, night(from), night(to));
    assert!(taken(2, 4).await.unwrap());
    assert!(taken(4, 7).await.unwrap());
    assert!(taken(0, 10).await.unwrap());
    assert!(!taken(0, 3).await.unwrap());
    assert!(!taken(5, 8).await.unwrap());
    assert!(
        !store
            .dates_taken(Uuid::new_v4(), night(3), night(5))
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_taken_down_place_is_hidden_from_checkout() {
    let Some(place) = Place::published().await else {
        return;
    };
    assert!(place.seen_by(place.guest).await.is_some());

    sqlx::query(
        "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
         VALUES ($1, $2, 'Taken down by the test', 'team')",
    )
    .bind(place.listing)
    .bind(place.host)
    .execute(&place.superuser)
    .await
    .unwrap();

    assert_eq!(place.seen_by(place.guest).await, None);
}

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{Days, Utc};
use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use crate::auth::{BoxError, DeletionChecker};
use crate::bookings::{self, BookingService, CreateBookingInput, PostgresBookingStore};
use crate::cancellations::{CancellationService, Event, PostgresCancellationStore, Publisher};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::testing;
use crate::verification::{self, DeletionResult};

#[derive(Default)]
struct Outside {
    removed: Mutex<Vec<String>>,
}

#[async_trait]
impl SignIns for Outside {
    async fn sign_in(&self, _: &str) -> Result<SignIn, BoxError> {
        Ok(SignIn {
            can_delete: true,
            emails: vec!["gone@example.test".to_owned()],
        })
    }

    async fn remove_sign_in(&self, clerk_user_id: &str) -> Result<(), BoxError> {
        self.removed.lock().unwrap().push(clerk_user_id.to_owned());
        Ok(())
    }
}

#[async_trait]
impl verification::IdDeleter for Outside {
    async fn delete_id_data(&self, _: Uuid) -> Result<DeletionResult, verification::Error> {
        Ok(DeletionResult::default())
    }
}

impl Publisher for Outside {
    fn publish(&self, _: Uuid, _: &str, _: &Event) {}
}

impl Disconnector for Outside {
    fn disconnect(&self, _: Uuid) {}
}

struct World {
    pool: PgPool,
    superuser: PgPool,
    store: Arc<PostgresAccountDeletionStore>,
    service: AccountDeletionService,
    bookings: BookingService,
    outside: Arc<Outside>,
    host: Uuid,
    listing: Uuid,
}

impl World {
    async fn new() -> Option<World> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let outside = Arc::new(Outside::default());
        let host = testing::signed_up_account(&pool).await;
        sqlx::query(
            "INSERT INTO app.account_names (account_id, display_name) VALUES ($1, 'Hana Host')",
        )
        .bind(host)
        .execute(&superuser)
        .await
        .unwrap();
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Leaving House".to_owned(),
                    description: "A complete listing used by the deletion integration test."
                        .to_owned(),
                    address: Address {
                        line1: format!("1 Gone Way {}", testing::unique_street_code()),
                        city: "Goneville".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 33.4512,
                        longitude: -112.1234,
                        ..Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::HOUSE,
                    max_guests: 4,
                    minimum_age_to_book: 21,
                    bedrooms: 2,
                    beds: 2,
                    bathrooms: 1.5,
                    amenities: vec![Amenity::WIFI],
                    ..CreateListingInput::default()
                },
            )
            .await
            .expect("create listing")
            .id;
        sqlx::query("UPDATE app.listings SET status = 'published' WHERE id = $1")
            .bind(listing)
            .execute(&superuser)
            .await
            .unwrap();
        let store = Arc::new(PostgresAccountDeletionStore::new(pool.clone()));
        let canceller = CancellationService::new(
            Arc::new(PostgresCancellationStore::new(pool.clone())),
            outside.clone(),
        );
        let service = AccountDeletionService::new(Dependencies {
            store: store.clone(),
            sign_ins: outside.clone(),
            canceller: Arc::new(canceller),
            id_data: outside.clone(),
            disconnector: outside.clone(),
        });
        Some(World {
            bookings: BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone()))),
            pool,
            superuser,
            store,
            service,
            outside,
            host,
            listing,
        })
    }

    async fn text(&self, query: &'static str, id: Uuid) -> String {
        sqlx::query_scalar(query)
            .bind(id)
            .fetch_one(&self.superuser)
            .await
            .unwrap_or_else(|error| panic!("{query}: {error}"))
    }

    async fn request(&self, starts_in: u64) -> (Result<Uuid, bookings::Error>, Uuid) {
        let guest = testing::signed_up_account(&self.pool).await;
        let starts_on = Utc::now()
            .date_naive()
            .checked_add_days(Days::new(starts_in))
            .unwrap();
        let booking = self
            .bookings
            .create_booking(
                guest,
                CreateBookingInput {
                    listing_id: self.listing,
                    starts_on,
                    ends_on: starts_on.checked_add_days(Days::new(2)).unwrap(),
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await;
        (booking.map(|booking| booking.id), guest)
    }

    async fn book(&self, starts_in: u64, status: &str) -> (Uuid, Uuid) {
        let (booking, guest) = self.request(starts_in).await;
        let booking = booking.expect("create booking");
        sqlx::query("UPDATE app.bookings SET status = $2 WHERE id = $1")
            .bind(booking)
            .bind(status)
            .execute(&self.superuser)
            .await
            .unwrap();
        (booking, guest)
    }
}

#[tokio::test]
async fn deleting_a_host_cancels_stays_ahead_and_removes_personal_data() {
    let Some(world) = World::new().await else {
        return;
    };
    let (ahead, _) = world.book(20, "confirmed").await;
    sqlx::query(
        "INSERT INTO app.listing_photos (id, listing_id, object_key, position) VALUES ($1, $2, $3, 0)",
    )
    .bind(Uuid::new_v4())
    .bind(world.listing)
    .bind(format!("listings/{}.sized.jpg", Uuid::new_v4()))
    .execute(&world.superuser)
    .await
    .unwrap();
    sqlx::query("UPDATE app.accounts SET banner_key = $2 WHERE id = $1")
        .bind(world.host)
        .bind(format!("banners/{}", Uuid::new_v4()))
        .execute(&world.superuser)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO app.age_confirmations (account_id, date_of_birth) VALUES ($1, '1990-01-01')",
    )
    .bind(world.host)
    .execute(&world.superuser)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.waitlist_signups (id, email, country) VALUES ($1, 'gone@example.test', 'US')
         ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::new_v4())
    .execute(&world.superuser)
    .await
    .unwrap();
    let oauth_client = format!("bgc_{}", Uuid::new_v4());
    sqlx::query(
        "INSERT INTO app.oauth_clients (id, name, redirect_uris) VALUES ($1, 'Test app', ARRAY['https://x.test/cb'])",
    )
    .bind(&oauth_client)
    .execute(&world.superuser)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.oauth_tokens (token_hash, kind, client_id, account_id, family_id, expires_at)
         VALUES ($3, 'refresh', $4, $1, $2, now() + interval '1 day')",
    )
    .bind(world.host)
    .bind(Uuid::new_v4())
    .bind(Uuid::new_v4().to_string())
    .bind(&oauth_client)
    .execute(&world.superuser)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by, lifted_at, lifted_by)
         VALUES ($1, $2, 'An earlier pause', 'team', now(), $2)",
    )
    .bind(world.listing)
    .bind(world.host)
    .execute(&world.superuser)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.host_pms_sign_ins (host_id, provider, sealed_tokens) VALUES ($1, 'hospitable', 'sealed')",
    )
    .bind(world.host)
    .execute(&world.superuser)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.listing_pms_properties (listing_id, host_id, provider, property_id)
         VALUES ($1, $2, 'hospitable', 'h-leaving')",
    )
    .bind(world.listing)
    .bind(world.host)
    .execute(&world.superuser)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.host_pms_tokens (host_id, provider, sealed_token) VALUES ($1, 'hospitable', 'sealed')",
    )
    .bind(world.host)
    .execute(&world.superuser)
    .await
    .unwrap();
    let stranger = testing::signed_up_account(&world.pool).await;
    sqlx::query(
        "INSERT INTO app.host_pms_sign_ins (host_id, provider, sealed_tokens) VALUES ($1, 'hospitable', 'sealed')",
    )
    .bind(stranger)
    .execute(&world.superuser)
    .await
    .unwrap();

    world.service.delete(world.host).await.expect("delete host");

    let checks: [(&str, Uuid, &str); 14] = [
        (
            "SELECT status FROM app.bookings WHERE id = $1",
            ahead,
            "cancelled",
        ),
        (
            "SELECT display_name FROM app.account_names WHERE account_id = $1",
            world.host,
            "Deleted user",
        ),
        (
            "SELECT host_name || '/' || (address_line1 <> '')::text FROM app.listings WHERE id = $1",
            world.listing,
            "Deleted user/true",
        ),
        (
            "SELECT app.listing_taken_down($1)::text",
            world.listing,
            "true",
        ),
        (
            "SELECT count(*)::text FROM app.listing_photos WHERE listing_id = $1",
            world.listing,
            "0",
        ),
        (
            "SELECT count(*)::text FROM app.released_documents WHERE host_id = $1",
            world.host,
            "3",
        ),
        (
            "SELECT count(*)::text FROM app.released_documents
             WHERE host_id = $1 AND object_key LIKE 'listings/%.card.jpg'",
            world.host,
            "1",
        ),
        (
            "SELECT count(*)::text FROM app.host_pms_tokens WHERE host_id = $1",
            world.host,
            "0",
        ),
        (
            "SELECT count(*)::text FROM app.age_confirmations WHERE account_id = $1",
            world.host,
            "0",
        ),
        (
            "SELECT count(*)::text FROM app.oauth_tokens WHERE account_id = $1",
            world.host,
            "0",
        ),
        (
            "SELECT count(*)::text FROM app.host_pms_sign_ins WHERE host_id = $1",
            world.host,
            "0",
        ),
        (
            "SELECT count(*)::text FROM app.listing_pms_properties WHERE host_id = $1",
            world.host,
            "0",
        ),
        (
            "SELECT count(*)::text FROM app.host_pms_sign_ins WHERE host_id = $1",
            stranger,
            "1",
        ),
        (
            "SELECT (signin_removed_at IS NOT NULL)::text FROM app.account_deletions WHERE account_id = $1",
            world.host,
            "true",
        ),
    ];
    for (query, id, want) in checks {
        assert_eq!(world.text(query, id).await, want, "{query}");
    }
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.waitlist_signups WHERE lower(email::text) = 'gone@example.test'",
    )
    .fetch_one(&world.superuser)
    .await
    .unwrap();
    assert_eq!(waiting, 0);
    assert!(world.store.is_deleted(world.host).await.unwrap());
    assert_eq!(world.outside.removed.lock().unwrap().len(), 1);
    let (outcome, _) = world.request(40).await;
    assert!(
        matches!(outcome, Err(bookings::Error::ListingPaused)),
        "a new booking: {outcome:?}"
    );
    let lifted =
        sqlx::query("UPDATE app.listing_suspensions SET lifted_at = now() WHERE listing_id = $1")
            .bind(world.listing)
            .execute(&world.superuser)
            .await;
    assert!(lifted.is_err(), "a deleted host's listing must stay paused");
    world
        .service
        .finish_pending()
        .await
        .expect("finish pending");
}

#[tokio::test]
async fn deleting_a_guest_leaves_a_confirmed_stay_and_removes_a_hostless_listing_address() {
    let Some(world) = World::new().await else {
        return;
    };
    let (booking, guest) = world.book(20, "confirmed").await;
    let preview = world.service.delete(guest).await.expect("delete guest");
    assert_eq!(preview.trips_ahead, 1, "{preview:?}");
    assert_eq!(
        world
            .text("SELECT status FROM app.bookings WHERE id = $1", booking)
            .await,
        "confirmed"
    );

    let unbooked = World::new().await.unwrap();
    unbooked
        .service
        .delete(unbooked.host)
        .await
        .expect("delete unbooked host");
    assert_eq!(
        unbooked
            .text(
                "SELECT status || '/' || address_line1 || '/' || latitude::text FROM app.listings WHERE id = $1",
                unbooked.listing,
            )
            .await,
        "draft//33.5"
    );
}

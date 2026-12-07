use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use super::summary::SummarizerStub;
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::profiles::{PostgresProfileStore, PublicProfileService};
use crate::{db, testing};

struct Pools {
    app: PgPool,
    superuser: PgPool,
}

async fn pools() -> Option<Pools> {
    let app = testing::pool().await?;
    let superuser = testing::superuser_pool()
        .await
        .expect("TEST_SUPERUSER_DATABASE_URL");
    Some(Pools { app, superuser })
}

async fn published_listing(pool: &PgPool, host_id: Uuid) -> Uuid {
    let input = CreateListingInput {
        title: "Integration House".to_owned(),
        description: "A complete listing used by the integration test.".to_owned(),
        address: Address {
            line1: format!("1 Test Way {}", testing::unique_street_code()),
            city: "Phoenix".to_owned(),
            country_code: "US".to_owned(),
            latitude: 33.4,
            longitude: -112.1,
            ..Address::default()
        },
        listing_type: ListingType::ENTIRE_PLACE,
        property_type: PropertyType::HOUSE,
        max_guests: 4,
        minimum_age_to_book: 21,
        bedrooms: 2,
        beds: 2,
        bathrooms: 1.5,
        amenities: vec![Amenity::WIFI, Amenity::KITCHEN],
        ..CreateListingInput::default()
    };
    let listing_id = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(host_id, input)
        .await
        .expect("create listing")
        .id;
    let mut tx = db::user_tx(pool, host_id).await.expect("begin");
    sqlx::query("UPDATE app.listings SET status = 'published' WHERE id = $1")
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .expect("publish");
    tx.commit().await.expect("commit");
    listing_id
}

async fn requested_booking(pool: &PgPool, guest_id: Uuid, listing_id: Uuid, days_ago: i32) -> Uuid {
    let booking_id = Uuid::new_v4();
    let mut tx = db::user_tx(pool, guest_id).await.expect("begin");
    sqlx::query(
        "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
			 VALUES ($1, $2, $3, 'requested', CURRENT_DATE - $4::integer, CURRENT_DATE - $4::integer + 1)",
    )
    .bind(booking_id)
    .bind(listing_id)
    .bind(guest_id)
    .bind(days_ago)
    .execute(&mut *tx)
    .await
    .expect("request booking");
    tx.commit().await.expect("commit");
    booking_id
}

async fn finish_as_administrator(superuser: &PgPool, booking_id: Uuid) {
    sqlx::query("UPDATE app.bookings SET status = 'completed', completed_at = now() WHERE id = $1")
        .bind(booking_id)
        .execute(superuser)
        .await
        .expect("finish booking");
}

async fn complete_expecting_no_change(
    pool: &PgPool,
    actor_id: Uuid,
    booking_id: Uuid,
) -> Result<(), String> {
    let failed = |error: sqlx::Error| error.to_string();
    let mut tx = db::user_tx(pool, actor_id).await.map_err(failed)?;
    let done = sqlx::query(
        "UPDATE app.bookings SET status = 'completed', completed_at = now() WHERE id = $1",
    )
    .bind(booking_id)
    .execute(&mut *tx)
    .await
    .map_err(failed)?;
    if done.rows_affected() != 0 {
        return Err(format!(
            "expected 0 row(s) affected, got {}",
            done.rows_affected()
        ));
    }
    tx.commit().await.map_err(failed)
}

fn review_of(booking_id: Uuid, rating: i64, comment: &str) -> CreateReviewInput {
    CreateReviewInput {
        booking_id,
        rating,
        comment: comment.to_owned(),
        categories: None,
    }
}

#[tokio::test]
async fn review_store_requires_completed_guest_booking() {
    let Some(pools) = pools().await else {
        return;
    };
    let pool = &pools.app;
    let host_id = testing::signed_up_account(pool).await;
    let guest_id = testing::signed_up_account(pool).await;
    let other_guest_id = testing::signed_up_account(pool).await;
    let listing_id = published_listing(pool, host_id).await;
    let booking_id = requested_booking(pool, guest_id, listing_id, 2).await;

    let _ = complete_expecting_no_change(pool, guest_id, booking_id).await;
    let mut tx = db::user_tx(pool, guest_id).await.expect("begin");
    let status: String = sqlx::query_scalar("SELECT status FROM app.bookings WHERE id = $1")
        .bind(booking_id)
        .fetch_one(&mut *tx)
        .await
        .expect("status");
    tx.commit().await.expect("commit");
    assert_eq!(status, "requested");
    assert!(
        complete_expecting_no_change(pool, host_id, booking_id)
            .await
            .is_err(),
        "a host completed a booking and opened reviews early"
    );

    finish_as_administrator(&pools.superuser, booking_id).await;
    let service = ReviewService::new(Arc::new(PostgresReviewStore::new(pool.clone())));

    let created = service
        .create_review(guest_id, review_of(booking_id, 5, "Excellent stay"))
        .await
        .expect("review");
    assert_eq!(created.listing_id, listing_id);
    assert_eq!(created.author_role, Role::Guest);
    let again = service
        .create_review(guest_id, review_of(booking_id, 4, "Again"))
        .await;
    assert!(matches!(again, Err(Error::ReviewAlreadyExists)));
    let spoofed = service
        .create_review(other_guest_id, review_of(booking_id, 4, "Spoofed"))
        .await;
    assert!(matches!(spoofed, Err(Error::BookingNotReviewable)));

    let mine = service
        .for_booking(guest_id, booking_id)
        .await
        .expect("booking reviews");
    assert_eq!(mine.mine.expect("mine").comment, "Excellent stay");
    let pending = service.pending(host_id).await.expect("pending");
    assert!(
        pending
            .iter()
            .any(|item| item.booking_id == booking_id && item.role == Role::Host)
    );
}

#[tokio::test]
async fn host_reads_reviews_of_a_guest_who_messaged_them() {
    let Some(pools) = pools().await else {
        return;
    };
    let pool = &pools.app;
    let past_host_id = testing::signed_up_account(pool).await;
    let asked_host_id = testing::signed_up_account(pool).await;
    let stranger_id = testing::signed_up_account(pool).await;
    let guest_id = testing::signed_up_account(pool).await;
    let past_listing_id = published_listing(pool, past_host_id).await;
    let asked_listing_id = published_listing(pool, asked_host_id).await;
    let booking_id = requested_booking(pool, guest_id, past_listing_id, 2).await;
    finish_as_administrator(&pools.superuser, booking_id).await;
    sqlx::query(
        "INSERT INTO app.guest_reviews (id, booking_id, listing_id, host_id, guest_id, rating, comment, author_name, created_at, published_at)
		 VALUES ($1, $2, $3, $4, $5, 5, 'Left it spotless', 'Pat', now(), now())",
    )
    .bind(Uuid::new_v4())
    .bind(booking_id)
    .bind(past_listing_id)
    .bind(past_host_id)
    .bind(guest_id)
    .execute(&pools.superuser)
    .await
    .expect("guest review");
    let conversation_id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at) VALUES ($1, $2, $3, $4, now())",
    )
    .bind(conversation_id)
    .bind(asked_listing_id)
    .bind(guest_id)
    .bind(asked_host_id)
    .execute(&pools.superuser)
    .await
    .expect("conversation");

    let store = Arc::new(PostgresReviewStore::new(pool.clone()));
    let service = ReviewService::new(store.clone());

    let profile =
        PublicProfileService::new(Arc::new(PostgresProfileStore::new(pool.clone())), None)
            .public(guest_id)
            .await
            .expect("public profile");
    let public = profile.guest_reviews;
    assert_eq!(public.count, 1);
    assert_eq!(public.average, 5.0);
    assert_eq!(public.reviews.len(), 1);
    assert_eq!(public.reviews[0].author_name, "Pat");

    let found = service
        .about_conversation_guest(asked_host_id, conversation_id)
        .await
        .expect("conversation guest reviews");
    assert_eq!(found.count, 1);
    assert_eq!(found.reviews.len(), 1);
    assert_eq!(found.reviews[0].comment, "Left it spotless");

    for outsider in [guest_id, stranger_id] {
        let refused = service
            .about_conversation_guest(outsider, conversation_id)
            .await;
        assert!(matches!(refused, Err(Error::ConversationNotFound)));
    }
    let stranger_view = store
        .about_guest(stranger_id, guest_id, 100)
        .await
        .expect("about guest");
    assert_eq!(stranger_view.count, 0);
}

struct SummaryFixture {
    pools: Pools,
    service: ReviewService,
    listing_id: Uuid,
    host_id: Uuid,
}

impl SummaryFixture {
    async fn reviewed_stay(&self, guest_id: Uuid, days_ago: i32) -> Uuid {
        let booking_id =
            requested_booking(&self.pools.app, guest_id, self.listing_id, days_ago).await;
        finish_as_administrator(&self.pools.superuser, booking_id).await;
        for (author, comment) in [
            (guest_id, "The circuit breaker kept tripping"),
            (self.host_id, "Quiet guest"),
        ] {
            self.service
                .create_review(author, review_of(booking_id, 4, comment))
                .await
                .expect("review");
        }
        booking_id
    }

    async fn as_administrator(&self, query: &'static str, bound: &[Uuid]) {
        let mut statement = sqlx::query(query);
        for value in bound {
            statement = statement.bind(*value);
        }
        statement
            .execute(&self.pools.superuser)
            .await
            .expect("administrator statement");
    }

    async fn expect_public_reviews(&self, wanted: usize) {
        let found = self
            .service
            .for_listing(self.listing_id)
            .await
            .expect("listing reviews");
        let summary = self
            .service
            .listing_summary(self.listing_id)
            .await
            .expect("summary");
        assert_eq!(found.count, wanted as i64);
        assert_eq!(found.reviews.len(), wanted);
        assert_eq!(summary.review_count, wanted as i64);
        if wanted == 0 {
            assert_eq!(summary.summary, "");
            assert_eq!(found.average, 0.0);
        }
        let batch = self
            .service
            .for_listings(&[self.listing_id, Uuid::new_v4()])
            .await
            .expect("batch");
        assert_eq!(batch.len(), wanted);
        for review in batch {
            assert_eq!(review.listing_id, self.listing_id);
            assert_ne!(review.listing_title, "");
        }
    }
}

#[tokio::test]
async fn review_summaries_are_cached_until_a_new_review_is_published() {
    let Some(pools) = pools().await else {
        return;
    };
    let pool = pools.app.clone();
    let host_id = testing::signed_up_account(&pool).await;
    let stranger_host_id = testing::signed_up_account(&pool).await;
    let guest_id = testing::signed_up_account(&pool).await;
    let other_guest_id = testing::signed_up_account(&pool).await;
    let listing_id = published_listing(&pool, host_id).await;
    let store = Arc::new(PostgresReviewStore::new(pool.clone()));
    let summarizer =
        SummarizerStub::answering("The house was great, but the circuit breaker kept tripping.");
    let fixture = SummaryFixture {
        pools,
        service: ReviewService::new(store.clone())
            .with_summaries(store.clone(), summarizer.clone()),
        listing_id,
        host_id,
    };
    let listing_state = || store.summary_state(Uuid::nil(), SummarySubject::Listing, listing_id);

    let first_booking = fixture.reviewed_stay(guest_id, 30).await;
    let summary = fixture.service.listing_summary(listing_id).await.unwrap();
    assert_eq!(summary.summary, "");
    assert_eq!(summary.review_count, 1);
    assert_eq!(summarizer.calls(), 0);

    fixture.reviewed_stay(guest_id, 20).await;
    fixture.reviewed_stay(other_guest_id, 10).await;
    for _ in 0..2 {
        let summary = fixture.service.listing_summary(listing_id).await.unwrap();
        assert_ne!(summary.summary, "");
        assert_eq!(summary.review_count, 3);
    }
    assert_eq!(summarizer.calls(), 1);

    let forged = |fingerprint: String, review_count| CachedSummary {
        fingerprint,
        review_count,
        summary: "Forged".to_owned(),
        ..CachedSummary::default()
    };
    store
        .save_summary(
            Uuid::nil(),
            SummarySubject::Listing,
            listing_id,
            &forged("0".repeat(32), 3),
        )
        .await
        .expect("save stale");
    let state = listing_state().await.unwrap();
    let cached = state.cached.expect("cached");
    assert_ne!(cached.summary, "Forged");
    assert_eq!(cached.fingerprint, state.fingerprint);

    summarizer.script().still_accurate = true;
    let before = listing_state().await.unwrap().cached.expect("cached");
    fixture.reviewed_stay(other_guest_id, 15).await;
    let summary = fixture.service.listing_summary(listing_id).await.unwrap();
    let after = listing_state().await.unwrap();
    assert_eq!(summarizer.calls(), 2);
    assert_eq!(summary.review_count, 4);
    assert_eq!(summary.summary, before.summary);
    let kept = after.cached.expect("cached");
    assert_eq!(kept.updated_at, before.updated_at);
    assert_eq!(kept.fingerprint, after.fingerprint);
    summarizer.script().still_accurate = false;

    fixture.reviewed_stay(guest_id, 5).await;
    let rewritten = "The house was great, but the circuit breaker and the hot water both failed.";
    summarizer.script().answer = rewritten.to_owned();
    let summary = fixture.service.listing_summary(listing_id).await.unwrap();
    assert_eq!(summarizer.calls(), 3);
    assert_eq!(summary.review_count, 5);
    assert_eq!(summary.summary, rewritten);

    for _ in 0..2 {
        let summary = fixture
            .service
            .booking_guest_summary(host_id, first_booking)
            .await
            .unwrap();
        assert_ne!(summary.summary, "");
        assert_eq!(summary.review_count, 3);
    }
    assert_eq!(summarizer.calls(), 4);
    assert_eq!(
        summarizer.script().requests[3].subject,
        SummarySubject::Guest
    );

    let hidden = store
        .summary_state(stranger_host_id, SummarySubject::Guest, guest_id)
        .await
        .unwrap();
    assert_eq!(hidden.cached, None);
    assert_eq!(hidden.review_count, 0);
    let owned = store
        .summary_state(host_id, SummarySubject::Guest, guest_id)
        .await
        .unwrap();
    store
        .save_summary(
            stranger_host_id,
            SummarySubject::Guest,
            guest_id,
            &forged(owned.fingerprint, owned.review_count),
        )
        .await
        .expect("save as stranger");
    let after = store
        .summary_state(host_id, SummarySubject::Guest, guest_id)
        .await
        .unwrap();
    assert_ne!(after.cached.expect("cached").summary, "Forged");

    let set_draft = "UPDATE app.listings SET status = 'draft' WHERE id = $1";
    let set_published = "UPDATE app.listings SET status = 'published' WHERE id = $1";
    fixture.as_administrator(set_draft, &[listing_id]).await;
    fixture.expect_public_reviews(0).await;
    fixture.as_administrator(set_published, &[listing_id]).await;
    fixture.expect_public_reviews(5).await;

    fixture
        .as_administrator(
            "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by) VALUES ($1, $2, 'Fraud report', 'team')",
            &[listing_id, host_id],
        )
        .await;
    fixture.expect_public_reviews(0).await;
    fixture
        .as_administrator(
            "DELETE FROM app.listing_suspensions WHERE listing_id = $1",
            &[listing_id],
        )
        .await;
    fixture.expect_public_reviews(5).await;
}

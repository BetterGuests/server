use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::super::service::card_key_of;
use super::super::*;
use super::database::{Fixture, input_at};
use crate::testing;

fn address(name: &str) -> CreateListingInput {
    input_at(
        format!("{} {name}", &testing::unique_street_code()[..8]),
        "",
        "85016",
    )
}

async fn test_account(admin: &PgPool) -> Uuid {
    let account_id = Uuid::new_v4();
    sqlx::query("INSERT INTO app.accounts (id, clerk_user_id) VALUES ($1, $2)")
        .bind(account_id)
        .bind(format!("user_test_{account_id}"))
        .execute(admin)
        .await
        .expect("account");
    account_id
}

async fn approve_proof(admin: &PgPool, listing: &Listing) {
    let reviewer = test_account(admin).await;
    sqlx::query(
        "INSERT INTO app.property_proofs (
            id, listing_id, host_id, document_type, object_key, content_type, size_bytes,
            address_key, unit_key, status, reviewed_by, reviewed_at, created_at, updated_at
        )
        SELECT $1, l.id, l.host_id, 'utility_bill', $2, 'application/pdf', 1000,
            l.address_key, l.unit_key, 'approved', $3, now(), now(), now()
        FROM app.listings l WHERE l.id = $4",
    )
    .bind(Uuid::new_v4())
    .bind(format!(
        "property-proofs/{}/{}.pdf",
        listing.id,
        Uuid::new_v4()
    ))
    .bind(reviewer)
    .bind(listing.id)
    .execute(admin)
    .await
    .expect("proof");
}

async fn stay_for(admin: &PgPool, listing: &Listing, status: &str, starts_in_days: i32) {
    let guest = test_account(admin).await;
    sqlx::query(
        "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, completed_at)
         VALUES ($1, $2, $3, $4, CURRENT_DATE + $5::integer, CURRENT_DATE + $5::integer + 2,
                 CASE WHEN $4 = 'completed' THEN now() END)",
    )
    .bind(Uuid::new_v4())
    .bind(listing.id)
    .bind(guest)
    .bind(status)
    .bind(starts_in_days)
    .execute(admin)
    .await
    .expect("stay");
}

async fn delete(fixture: &Fixture, listing: &Listing) -> Result<(), Error> {
    fixture
        .service
        .delete_listing(listing.host_id, listing.id)
        .await
}

fn is_stranger_refusal(outcome: &Result<(), Error>) -> bool {
    matches!(
        outcome,
        Err(Error::NotListingOwner | Error::ListingNotFound)
    )
}

#[tokio::test]
async fn a_host_can_delete_only_an_untouched_listing() {
    let (Some(fixture), Some(admin)) = (Fixture::new().await, testing::superuser_pool().await)
    else {
        return;
    };
    let draft = || fixture.create(address("Delete Way"));

    let listing = draft().await;
    let stranger = fixture
        .service
        .delete_listing(Uuid::new_v4(), listing.id)
        .await;
    assert!(is_stranger_refusal(&stranger), "{stranger:?}");
    delete(&fixture, &listing).await.expect("host deletes");

    let pictured = draft().await;
    fixture.price_and_picture(&pictured).await;
    let proven = draft().await;
    approve_proof(&admin, &proven).await;
    let published = draft().await;
    fixture.price_and_picture(&published).await;
    approve_proof(&admin, &published).await;
    fixture.publish(&published).await.expect("publish");
    for listing in [pictured, proven, published] {
        delete(&fixture, &listing).await.expect("delete");
        assert!(matches!(
            delete(&fixture, &listing).await,
            Err(Error::ListingNotFound)
        ));
    }
}

async fn published(fixture: &Fixture, admin: &PgPool, input: CreateListingInput) -> Listing {
    let listing = fixture.create(input).await;
    fixture.price_and_picture(&listing).await;
    approve_proof(admin, &listing).await;
    fixture.publish(&listing).await.expect("publish");
    listing
}

async fn host_lists(fixture: &Fixture, listing: &Listing) -> bool {
    fixture
        .store
        .list_for_host(listing.host_id)
        .await
        .expect("host listings")
        .iter()
        .any(|found| found.id == listing.id)
}

#[tokio::test]
async fn a_listing_with_history_is_removed_from_the_host_instead_of_deleted() {
    let (Some(fixture), Some(admin)) = (Fixture::new().await, testing::superuser_pool().await)
    else {
        return;
    };
    let publish = || published(&fixture, &admin, address("Archive Way"));

    let finished = publish().await;
    stay_for(&admin, &finished, "completed", -10).await;
    delete(&fixture, &finished).await.expect("remove");
    assert!(!host_lists(&fixture, &finished).await);
    let public = fixture.store.list_published().await.expect("public");
    assert!(public.iter().all(|found| found.id != finished.id));
    delete(&fixture, &finished)
        .await
        .expect("removing twice stays quiet");
    assert!(matches!(
        fixture.publish(&finished).await,
        Err(Error::ListingNotFound)
    ));

    let upcoming = publish().await;
    stay_for(&admin, &upcoming, "confirmed", 20).await;
    let refused = delete(&fixture, &upcoming)
        .await
        .expect_err("upcoming stay");
    assert!(matches!(refused, Error::RemoveUpcoming), "{refused}");
    assert!(refused.is_listing_in_use());
    assert!(host_lists(&fixture, &upcoming).await);

    let kept = publish().await;
    stay_for(&admin, &kept, "completed", -10).await;
    let stranger = fixture
        .service
        .delete_listing(Uuid::new_v4(), kept.id)
        .await;
    assert!(is_stranger_refusal(&stranger), "{stranger:?}");
}

async fn removed(fixture: &Fixture, admin: &PgPool, days_ago: i32) -> Listing {
    let mut input = address("Purge Way");
    input.address.latitude = 33.4567;
    input.address.longitude = -112.1234;
    let listing = published(fixture, admin, input).await;
    stay_for(admin, &listing, "completed", -days_ago - 5).await;
    sqlx::query(
        "INSERT INTO app.listing_arrival_guides (listing_id, host_id, entry_instructions, entry_code, wifi_name, wifi_password, checkout_instructions, updated_at)
         VALUES ($1, $2, 'Lockbox', '4821', 'Wifi', 'secret', 'Lock up', now())",
    )
    .bind(listing.id)
    .bind(listing.host_id)
    .execute(admin)
    .await
    .expect("arrival guide");
    delete(fixture, &listing).await.expect("remove");
    sqlx::query(
        "UPDATE app.listings SET archived_at = now() - make_interval(days => $2) WHERE id = $1",
    )
    .bind(listing.id)
    .bind(days_ago)
    .execute(admin)
    .await
    .expect("age removal");
    listing
}

struct Kept {
    description: String,
    line1: String,
    latitude: f64,
    purged: bool,
    photos: i64,
    guides: i64,
    bookings: i64,
}

async fn kept(admin: &PgPool, listing: &Listing) -> Kept {
    let row = sqlx::query(
        "SELECT l.description, coalesce(l.address_line1, 'NULL'), l.latitude, l.purged_at IS NOT NULL,
                (SELECT count(*) FROM app.listing_photos WHERE listing_id = l.id),
                (SELECT count(*) FROM app.listing_arrival_guides WHERE listing_id = l.id),
                (SELECT count(*) FROM app.bookings WHERE listing_id = l.id)
         FROM app.listings l WHERE l.id = $1",
    )
    .bind(listing.id)
    .fetch_one(admin)
    .await
    .expect("listing row");
    Kept {
        description: row.get(0),
        line1: row.get(1),
        latitude: row.get(2),
        purged: row.get(3),
        photos: row.get(4),
        guides: row.get(5),
        bookings: row.get(6),
    }
}

async fn purge(fixture: &Fixture) -> i64 {
    fixture.store.purge_archived(180, 100).await.expect("purge")
}

#[tokio::test]
async fn a_removed_listing_keeps_only_what_the_payments_need() {
    let (Some(fixture), Some(admin)) = (Fixture::new().await, testing::superuser_pool().await)
    else {
        return;
    };

    let old = removed(&fixture, &admin, 200).await;
    let photo_keys: Vec<String> = sqlx::query_scalar(
        "UPDATE app.listing_photos SET object_key = object_key || '.sized.jpg' WHERE listing_id = $1 RETURNING object_key",
    )
    .bind(old.id)
    .fetch_all(&admin)
    .await
    .expect("photo keys");
    assert!(!photo_keys.is_empty());
    assert!(purge(&fixture).await >= 1);
    let row = kept(&admin, &old).await;
    assert!(row.purged);
    assert_eq!(row.description, "This listing was removed.");
    assert_eq!(row.line1, "");
    assert_eq!(row.latitude, 33.5);
    assert_eq!((row.photos, row.guides, row.bookings), (0, 0, 1));
    let queued: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.released_documents WHERE object_key = ANY ($1) AND deleted_at IS NULL",
    )
    .bind(&photo_keys)
    .fetch_one(&admin)
    .await
    .expect("queued photos");
    assert_eq!(queued, photo_keys.len() as i64);
    let card_keys: Vec<String> = photo_keys
        .iter()
        .filter_map(|key| card_key_of(key))
        .collect();
    let cards: i64 = sqlx::query_scalar(
        "SELECT count(*) FILTER (WHERE object_key LIKE '%.card.jpg' AND object_key = ANY ($1))
         FROM app.released_documents WHERE deleted_at IS NULL",
    )
    .bind(&card_keys)
    .fetch_one(&admin)
    .await
    .expect("queued cards");
    assert_eq!(cards, photo_keys.len() as i64);

    let recent = removed(&fixture, &admin, 10).await;
    purge(&fixture).await;
    let row = kept(&admin, &recent).await;
    assert!(!row.purged && !row.line1.is_empty() && row.photos > 0 && row.guides > 0);

    let held = removed(&fixture, &admin, 200).await;
    sqlx::query(
        "INSERT INTO app.payment_disputes (id, stripe_dispute_id, booking_id, status, reason, amount_cents, last_event_at)
         SELECT gen_random_uuid(), 'dp_' || replace(gen_random_uuid()::text, '-', ''), b.id, 'needs_response', 'fraudulent', 5000, now() - interval '300 days'
         FROM app.bookings b WHERE b.listing_id = $1",
    )
    .bind(held.id)
    .execute(&admin)
    .await
    .expect("dispute");
    purge(&fixture).await;
    assert!(!kept(&admin, &held).await.purged);

    removed(&fixture, &admin, 200).await;
    assert!(purge(&fixture).await >= 1);
    assert_eq!(purge(&fixture).await, 0);
}

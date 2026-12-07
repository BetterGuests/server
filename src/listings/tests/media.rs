use uuid::Uuid;

use super::super::service::{MAX_PHOTO_BYTES, photo_key_prefix};
use super::super::*;
use super::stubs::*;

#[tokio::test]
async fn a_photo_upload_ticket_is_scoped_to_the_listing() {
    let harness = Harness::new();
    let ticket = harness
        .service
        .request_photo_upload(harness.store.owner, harness.listing_id, "image/png", 4096)
        .await
        .expect("ticket");
    assert!(
        ticket
            .photo_key
            .starts_with(&format!("listings/{}/", harness.listing_id))
    );
    assert!(ticket.photo_key.ends_with(".png"), "{ticket:?}");
}

#[tokio::test]
async fn photo_uploads_refuse_strangers_and_bad_files() {
    let harness = Harness::new();
    let stranger = harness
        .service
        .request_photo_upload(Uuid::new_v4(), harness.listing_id, "image/png", 10)
        .await;
    assert!(matches!(stranger, Err(Error::NotListingOwner)));
    for (content_type, size) in [
        ("application/pdf", 10),
        ("image/svg+xml", 10),
        ("image/png", 0),
        ("image/png", MAX_PHOTO_BYTES as i64 + 1),
    ] {
        let outcome = harness
            .service
            .request_photo_upload(harness.store.owner, harness.listing_id, content_type, size)
            .await;
        assert!(
            matches!(outcome, Err(Error::PhotoRejected)),
            "{content_type} {size}"
        );
    }
}

#[tokio::test]
async fn only_this_listings_own_uploads_can_be_attached() {
    let harness = Harness::new();
    let listing_id = harness.listing_id;
    for key in [
        own_key(Uuid::new_v4()),
        format!("property-proofs/{listing_id}/{}.jpg", Uuid::new_v4()),
        format!("{}../secret.jpg", photo_key_prefix(listing_id)),
        String::new(),
    ] {
        let outcome = harness.add(&key, "").await;
        assert!(matches!(outcome, Err(Error::InvalidPhotoKey)), "{key}");
    }
    assert!(harness.store.state().added.is_empty());
}

#[tokio::test]
async fn adding_a_photo_checks_the_stored_file_and_returns_signed_urls() {
    let harness = Harness::new();
    harness.objects.state().missing = true;
    let missing = harness.add(&harness.own_key(), "").await;
    assert!(matches!(missing, Err(Error::PhotoNotUploaded)));

    harness.objects.state().missing = false;
    harness.objects.state().info = ObjectInfo {
        size: 10,
        content_type: "text/html".to_owned(),
    };
    let disguised = harness.own_key();
    let outcome = harness.add(&disguised, "").await;
    assert!(matches!(outcome, Err(Error::PhotoRejected)));
    assert!(harness.objects.deleted().contains(&disguised));

    harness.objects.state().info = ObjectInfo {
        size: 10,
        content_type: "image/jpeg".to_owned(),
    };
    let setup = harness
        .add(&harness.own_key(), "  Front porch  ")
        .await
        .expect("added");
    assert_eq!(setup.photos.len(), 1);
    assert_eq!(setup.photos[0].alt_text, "Front porch");
    assert!(
        setup.photos[0]
            .url
            .starts_with("https://storage.test/get/listings/")
    );
}

#[tokio::test]
async fn removing_a_photo_deletes_only_this_listings_files() {
    let harness = Harness::new();
    let remove = || {
        harness
            .service
            .remove_photo(harness.store.owner, harness.listing_id, Uuid::new_v4())
    };
    harness.store.state().removed = "legacy/shared.jpg".to_owned();
    remove().await.expect("remove legacy");
    assert!(harness.objects.deleted().is_empty());

    let own = harness.own_key();
    harness.store.state().removed.clone_from(&own);
    remove().await.expect("remove own");
    assert!(harness.objects.deleted().contains(&own));
}

#[tokio::test]
async fn the_nightly_price_must_be_within_bounds() {
    let harness = Harness::new();
    let set = |cents| {
        harness
            .service
            .set_price(harness.store.owner, harness.listing_id, cents)
    };
    for cents in [-1, 0, 99, 10_000_001] {
        assert!(
            matches!(set(cents).await, Err(Error::InvalidPrice)),
            "{cents}"
        );
    }
    set(12_500).await.expect("price");
    assert_eq!(harness.store.state().price, 12_500);
}

#[tokio::test]
async fn a_draft_cannot_name_storage_objects_at_creation() {
    let mut input = valid_create_input();
    input.photos = vec![CreateListingPhotoInput {
        object_key: "property-proofs/x/y.pdf".to_owned(),
        ..CreateListingPhotoInput::default()
    }];
    let outcome = service_without_media()
        .create_listing(Uuid::new_v4(), input)
        .await;
    assert!(outcome.is_err_and(|error| error.is_invalid_listing()));
}

fn pictured(harness: &Harness, ids: &[Uuid]) {
    harness.store.state().setup.photos = ids
        .iter()
        .map(|id| ListingPhoto {
            id: *id,
            object_key: harness.own_key(),
            ..ListingPhoto::default()
        })
        .collect();
}

#[tokio::test]
async fn photos_can_be_reordered_so_another_becomes_the_cover() {
    let harness = Harness::new();
    let [first, second, third] = [Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4()];
    pictured(&harness, &[first, second, third]);
    let setup = harness
        .service
        .reorder_photos(
            harness.store.owner,
            harness.listing_id,
            &[third, first, second],
        )
        .await
        .expect("reorder");
    let order: Vec<Uuid> = setup.photos.iter().map(|photo| photo.id).collect();
    assert_eq!(order, vec![third, first, second]);
}

#[tokio::test]
async fn a_photo_order_must_name_each_photo_once() {
    let harness = Harness::new();
    let [first, second] = [Uuid::new_v4(), Uuid::new_v4()];
    pictured(&harness, &[first, second]);
    for order in [
        vec![],
        vec![first, first],
        vec![first],
        vec![first, Uuid::new_v4()],
    ] {
        let outcome = harness
            .service
            .reorder_photos(harness.store.owner, harness.listing_id, &order)
            .await;
        assert!(
            matches!(outcome, Err(Error::PhotoOrderMismatch)),
            "{order:?}"
        );
    }
}

#[tokio::test]
async fn a_minimum_stay_must_be_bookable() {
    for (nights, refused) in [(0, true), (1, false), (90, false), (91, true)] {
        let harness = Harness::new();
        let outcome = harness
            .service
            .set_minimum_nights(harness.store.owner, harness.listing_id, nights)
            .await;
        let saved = harness.store.state().minimum_nights;
        if refused {
            assert!(matches!(outcome, Err(Error::InvalidMinimumNights)));
            assert_eq!(saved, 0, "{nights}");
        } else {
            outcome.expect("saved");
            assert_eq!(saved, nights);
        }
    }
}

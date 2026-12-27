use chrono::{TimeDelta, Utc};
use futures_util::future::join_all;
use uuid::Uuid;

use super::super::*;
use super::database::{Fixture, input_at};
use super::stubs::own_key;
use crate::testing;

fn street(prefix: &str, name: &str) -> String {
    format!("{prefix}{} {name}", &testing::unique_street_code()[..6])
}

async fn draft_at(fixture: &Fixture, line1: &str, line2: &str, postal_code: &str) -> Listing {
    let listing = fixture
        .create(input_at(line1.to_owned(), line2, postal_code))
        .await;
    fixture.price_and_picture(&listing).await;
    listing
}

#[tokio::test]
async fn publishing_blocks_a_second_host_at_the_same_address_despite_formatting() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let street = street("9", "Dedupe Way");
    let first = draft_at(&fixture, &street, "", "85001").await;
    let second = draft_at(&fixture, &format!("  {street}.  "), "", "85 001").await;
    fixture.publish(&first).await.expect("first publishes");
    let refused = fixture.publish(&second).await;
    assert!(
        matches!(refused, Err(Error::DuplicateListing)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn publishing_allows_different_units_and_overlapping_drafts() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let tower = street("7", "Tower Rd");
    let first = draft_at(&fixture, &tower, "Unit 1", "85001").await;
    let second = draft_at(&fixture, &tower, "Unit 2", "85001").await;
    fixture.publish(&first).await.expect("first unit");
    fixture.publish(&second).await.expect("second unit");

    let lane = street("5", "Draft Ln");
    draft_at(&fixture, &lane, "", "85001").await;
    draft_at(&fixture, &lane, "", "85001").await;
}

#[tokio::test]
async fn concurrent_publishing_publishes_exactly_one() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let street = street("3", "Race St");
    let mut drafts = Vec::new();
    for _ in 0..3 {
        drafts.push(draft_at(&fixture, &street, "", "85001").await);
    }
    let results = join_all(drafts.iter().map(|listing| fixture.publish(listing))).await;
    let mut published = 0;
    for result in results {
        match result {
            Ok(()) => published += 1,
            Err(Error::DuplicateListing) => {}
            Err(error) => panic!("unexpected error: {error}"),
        }
    }
    assert_eq!(published, 1);
}

#[tokio::test]
async fn publishing_refuses_strangers_and_missing_listings_but_needs_no_proof() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let listing = draft_at(&fixture, &street("1", "Owner Ave"), "", "85001").await;
    let stranger = fixture
        .service
        .publish_listing(Uuid::new_v4(), listing.id)
        .await;
    assert!(
        matches!(
            stranger,
            Err(Error::NotListingOwner | Error::ListingNotFound)
        ),
        "{stranger:?}"
    );
    let missing = fixture
        .service
        .publish_listing(Uuid::new_v4(), Uuid::new_v4())
        .await;
    assert!(matches!(missing, Err(Error::ListingNotFound)));
    fixture
        .publish(&listing)
        .await
        .expect("a verified host publishes without a proof");
}

#[tokio::test]
async fn the_publish_date_survives_republishing() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let listing = draft_at(&fixture, &street("4", "Fresh Ct"), "", "85001").await;
    let before = Utc::now() - TimeDelta::seconds(1);
    let published_at = async || {
        fixture
            .store
            .get_published(listing.id)
            .await
            .expect("public")
            .published_at
            .expect("publish date")
    };
    fixture.publish(&listing).await.expect("publish");
    let first = published_at().await;
    assert!(first >= before, "{first} predates {before}");
    fixture.publish(&listing).await.expect("republish");
    assert_eq!(published_at().await, first);
}

#[tokio::test]
async fn publishing_requires_a_price_then_five_photos() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let store = &fixture.store;
    let listing = fixture
        .create(input_at(street("6", "Bare Rd"), "", ""))
        .await;
    let (host, id) = (listing.host_id, listing.id);
    let passed = PhotoScreening::default;

    assert!(matches!(
        fixture.publish(&listing).await,
        Err(Error::PriceRequired)
    ));
    store.set_price(host, id, 9900).await.expect("price");
    assert!(matches!(
        fixture.publish(&listing).await,
        Err(Error::PhotoRequired)
    ));
    let first = fixture.add_photo(&listing, passed()).await;
    let again = ListingPhoto {
        id: Uuid::new_v4(),
        object_key: first.object_key.clone(),
        ..ListingPhoto::default()
    };
    assert!(matches!(
        store.add_photo(host, id, &again).await,
        Err(Error::PhotoAlreadyAdded)
    ));
    for _ in 0..3 {
        fixture.add_photo(&listing, passed()).await;
    }
    assert!(matches!(
        fixture.publish(&listing).await,
        Err(Error::PhotoRequired)
    ));
    let second = fixture.add_photo(&listing, passed()).await;
    fixture.publish(&listing).await.expect("publish");
    fixture.link(&listing).await;
    assert!(matches!(
        store.remove_photo(host, id, first.id).await,
        Err(Error::LastPhoto)
    ));

    fixture.add_photo(&listing, passed()).await;
    let key = store
        .remove_photo(host, id, first.id)
        .await
        .expect("remove");
    assert_eq!(key, first.object_key);
    let setup = MediaStore::setup(store, host, id).await.expect("setup");
    assert_eq!(setup.nightly_price_cents, 9900);
    assert_eq!(setup.booking_url, "https://book.example.com/place");
    assert!(!setup.booking_url_fills_dates);
    assert_eq!(setup.photos.len(), 5);
    assert_eq!(setup.photos[0].position, 1);

    store.set_booking_url(host, id, "").await.expect("clear");
    let cleared = MediaStore::setup(store, host, id).await.expect("setup");
    assert_eq!(cleared.booking_url, "");
    let dated = "https://book.example.com/place?in=2027-01-03&out=2027-01-05";
    store.set_booking_url(host, id, dated).await.expect("dated");
    let setup = MediaStore::setup(store, host, id).await.expect("setup");
    assert!(setup.booking_url_fills_dates);

    let stranger = Uuid::new_v4();
    assert!(matches!(
        MediaStore::setup(store, stranger, id).await,
        Err(Error::NotListingOwner)
    ));
    assert!(matches!(
        store.set_price(stranger, id, 100).await,
        Err(Error::NotListingOwner)
    ));
    assert!(matches!(
        store
            .set_booking_url(stranger, id, "https://elsewhere.example.com/")
            .await,
        Err(Error::NotListingOwner)
    ));
    assert!(matches!(
        store.remove_photo(stranger, id, second.id).await,
        Err(Error::NotListingOwner)
    ));
    store
        .set_minimum_nights(host, id, 3)
        .await
        .expect("minimum nights");
}

#[tokio::test]
async fn publishing_waits_until_every_photo_has_passed_its_check() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let store = &fixture.store;
    let listing = draft_at(&fixture, &street("7", "Checked Rd"), "", "85001").await;
    let (host, id) = (listing.host_id, listing.id);
    let pending = fixture.add_photo(&listing, PhotoScreening::PENDING).await;
    assert!(matches!(
        fixture.publish(&listing).await,
        Err(Error::PhotosRefused)
    ));
    let refusal = ScreeningVerdict {
        photo_id: pending.id,
        upload_key: pending.object_key.clone(),
        refusal: Some(PhotoRefusal::UNRELATED),
        ..ScreeningVerdict::default()
    };
    let recorded = store.record_screening(host, id, &refusal).await;
    assert!(recorded.expect("record"));
    let again = store.record_screening(host, id, &refusal).await;
    assert!(!again.expect("a second verdict must not apply"));
    let setup = MediaStore::setup(store, host, id).await.expect("setup");
    let last = setup.photos.last().expect("photo");
    assert_eq!(last.screening, PhotoScreening::REFUSED);
    assert_eq!(last.refusal, Some(PhotoRefusal::UNRELATED));
    assert!(matches!(
        fixture.publish(&listing).await,
        Err(Error::PhotosRefused)
    ));
    store
        .remove_photo(host, id, pending.id)
        .await
        .expect("remove");
    fixture.publish(&listing).await.expect("publish");
}

#[tokio::test]
async fn a_checked_photo_moves_to_its_checked_key() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let store = &fixture.store;
    let listing = draft_at(&fixture, &street("8", "Passed Rd"), "", "85001").await;
    let (host, id) = (listing.host_id, listing.id);
    let pending = fixture.add_photo(&listing, PhotoScreening::PENDING).await;
    let checked_key = own_key(id);
    let verdict = ScreeningVerdict {
        photo_id: pending.id,
        upload_key: pending.object_key,
        screened_key: checked_key.clone(),
        ..ScreeningVerdict::default()
    };
    let recorded = store.record_screening(host, id, &verdict).await;
    assert!(recorded.expect("record"));
    let setup = MediaStore::setup(store, host, id).await.expect("setup");
    let last = setup.photos.last().expect("photo");
    assert_eq!(last.screening, PhotoScreening::PASSED);
    assert_eq!(last.object_key, checked_key);
}

#[tokio::test]
async fn reordering_rewrites_every_position_and_refuses_a_partial_order() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let store = &fixture.store;
    let listing = fixture
        .create(input_at(street("7", "Order Rd"), "", ""))
        .await;
    let (host, id) = (listing.host_id, listing.id);
    let mut ids = Vec::new();
    for _ in 0..3 {
        ids.push(
            fixture
                .add_photo(&listing, PhotoScreening::default())
                .await
                .id,
        );
    }
    let wanted = [ids[2], ids[0], ids[1]];
    store
        .reorder_photos(host, id, &wanted)
        .await
        .expect("reorder");
    let setup = MediaStore::setup(store, host, id).await.expect("setup");
    let placed: Vec<(Uuid, i64)> = setup
        .photos
        .iter()
        .map(|photo| (photo.id, photo.position))
        .collect();
    assert_eq!(placed, [(wanted[0], 0), (wanted[1], 1), (wanted[2], 2)]);
    assert!(matches!(
        store.reorder_photos(host, id, &wanted[..2]).await,
        Err(Error::PhotoOrderMismatch)
    ));
}

#[tokio::test]
async fn only_the_host_can_change_a_listings_name_and_description() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let line1 = format!("9 Words Road {}", testing::unique_street_code());
    let listing = draft_at(&fixture, &line1, "", "85001").await;
    let (host, id) = (listing.host_id, listing.id);
    let service = fixture
        .service
        .clone()
        .with_media(std::sync::Arc::new(fixture.store.clone()), None);
    let story = "A quiet cabin with a wide porch by the water.";
    let setup = service
        .set_words(host, id, "  Lake cabin ", story)
        .await
        .expect("words");
    assert_eq!(
        (setup.title.as_str(), setup.description.as_str()),
        ("Lake cabin", story)
    );
    for (title, description) in [
        ("Abc", story),
        ("Lake cabin", "Too short"),
        (
            "Lake cabin",
            "Email me at host@example.com to book this cabin.",
        ),
    ] {
        let refused = service.set_words(host, id, title, description).await;
        assert!(
            matches!(
                refused,
                Err(Error::InvalidListing(_) | Error::ListingContact)
            ),
            "{refused:?}"
        );
    }
    let stranger = fixture.signed_up_host().await;
    let refused = service.set_words(stranger, id, "Stolen cabin", story).await;
    assert!(
        matches!(
            refused,
            Err(Error::NotListingOwner | Error::ListingNotFound)
        ),
        "{refused:?}"
    );
    let kept = service.setup(host, id).await.expect("setup");
    assert_eq!(kept.title, "Lake cabin");
}

#[tokio::test]
async fn saved_house_rules_replace_the_old_ones_and_show_in_setup() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let line1 = format!("9 Rules Road {}", testing::unique_street_code());
    let listing = draft_at(&fixture, &line1, "", "85001").await;
    let (host, id) = (listing.host_id, listing.id);
    let service = fixture
        .service
        .clone()
        .with_media(std::sync::Arc::new(fixture.store.clone()), None);
    let rules = |titles: &[&str]| {
        titles
            .iter()
            .map(|title| HouseRule {
                title: (*title).to_owned(),
                description: String::new(),
            })
            .collect::<Vec<_>>()
    };
    service
        .set_rules(host, id, rules(&["No parties or events", "No fireworks"]))
        .await
        .expect("rules");
    let setup = service
        .set_rules(host, id, rules(&["No shoes indoors"]))
        .await
        .expect("rules");
    assert!(setup.rules_set && !setup.title.is_empty());
    assert_eq!(setup.rules, rules(&["No shoes indoors"]));
    let stranger = fixture.signed_up_host().await;
    let refused = service.set_rules(stranger, id, Vec::new()).await;
    assert!(
        matches!(
            refused,
            Err(Error::NotListingOwner | Error::ListingNotFound)
        ),
        "{refused:?}"
    );
}

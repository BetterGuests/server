use uuid::Uuid;

use super::super::*;
use super::database::{Fixture, input_at};
use crate::{db, testing};

fn wanted() -> ListingDetails {
    ListingDetails {
        title: "Name from Hospitable".to_owned(),
        description: "A description copied over from Hospitable.".to_owned(),
        max_guests: 9,
        bedrooms: 4,
        beds: 5,
        bathrooms: 3.5,
        nightly_cents: Some(31_000),
    }
}

async fn live_listing(fixture: &Fixture) -> Listing {
    let listing = fixture
        .create(input_at(testing::unique_street_code(), "", "85016"))
        .await;
    fixture.price_and_picture(&listing).await;
    fixture.publish(&listing).await.expect("publish");
    listing
}

async fn photo_ids(fixture: &Fixture, listing: &Listing) -> Vec<Uuid> {
    let photos = fixture.service_photos(listing).await;
    photos.iter().map(|photo| photo.id).collect()
}

impl Fixture {
    async fn service_photos(&self, listing: &Listing) -> Vec<ListingPhoto> {
        self.store
            .setup(listing.host_id, listing.id)
            .await
            .expect("setup")
            .photos
    }
}

#[tokio::test]
async fn overwriting_keeps_the_listing_live_and_its_address() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let listing = live_listing(&fixture).await;
    let overwrite = |host_id, details| {
        let service = fixture.service.clone();
        async move {
            service
                .overwrite_details(host_id, listing.id, &details)
                .await
        }
    };

    overwrite(listing.host_id, wanted())
        .await
        .expect("overwrite");
    let unpriced = ListingDetails {
        nightly_cents: None,
        ..wanted()
    };
    overwrite(listing.host_id, unpriced).await.expect("again");

    let found = fixture
        .service
        .details_for_host(listing.host_id)
        .await
        .expect("details");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].details, wanted());
    assert_eq!(found[0].line1, listing.address.line1);
    assert_eq!(found[0].status, ListingStatus::PUBLISHED);
    assert_eq!(found[0].photo_count, 5);

    let stranger = overwrite(Uuid::new_v4(), wanted()).await;
    assert!(stranger.is_err());
    let contact = ListingDetails {
        description: "Call me on 415 555 0123 or write to me@example.com to book.".to_owned(),
        ..wanted()
    };
    assert!(matches!(
        overwrite(listing.host_id, contact).await,
        Err(Error::ListingContact)
    ));
}

#[tokio::test]
async fn a_listing_without_a_street_is_still_read() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let listing = fixture
        .create(input_at(testing::unique_street_code(), "", "85016"))
        .await;
    let mut tx = db::user_tx(&fixture.pool, listing.host_id)
        .await
        .expect("begin");
    let cleared = sqlx::query("UPDATE app.listings SET address_line1 = NULL WHERE id = $1")
        .bind(listing.id)
        .execute(&mut *tx)
        .await
        .expect("clear street");
    assert_eq!(cleared.rows_affected(), 1);
    tx.commit().await.expect("commit");

    let found = fixture
        .service
        .details_for_host(listing.host_id)
        .await
        .expect("details");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].line1, "");
    assert_eq!(found[0].city, listing.address.city);
}

#[tokio::test]
async fn settling_photos_orders_them_and_never_leaves_a_live_listing_short() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let listing = live_listing(&fixture).await;
    let old = photo_ids(&fixture, &listing).await;
    let mut new = Vec::new();
    for _ in 0..5 {
        new.push(fixture.add_photo(&listing, PhotoScreening::PASSED).await.id);
    }
    new.reverse();
    let settle = |settlement: PhotoSettlement| {
        let store = fixture.store.clone();
        async move {
            store
                .settle_photos(listing.host_id, listing.id, &settlement)
                .await
        }
    };

    let too_many = settle(PhotoSettlement {
        remove: [old.clone(), vec![new[0]]].concat(),
        first: Vec::new(),
        undoing: false,
    })
    .await;
    assert!(matches!(too_many, Err(Error::LastPhoto)));

    let removed = settle(PhotoSettlement {
        remove: old,
        first: new.clone(),
        undoing: false,
    })
    .await
    .expect("settle");
    assert_eq!(removed.len(), 5);
    assert_eq!(photo_ids(&fixture, &listing).await, new);
}

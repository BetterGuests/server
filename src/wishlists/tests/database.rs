use std::sync::Arc;
use std::time::Duration;

use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::super::*;
use crate::account_deletion::{self, PostgresAccountDeletionStore};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingDeleteStore, ListingService, ListingType,
    PostgresListingStore, PropertyType,
};
use crate::{db, testing};

struct World {
    pool: PgPool,
    superuser: PgPool,
    service: Arc<WishlistService>,
    guest: Uuid,
    stranger: Uuid,
}

async fn new_world() -> Option<World> {
    let pool = testing::pool().await?;
    let superuser = testing::superuser_pool().await?;
    Some(World {
        service: Arc::new(WishlistService::new(Arc::new(PostgresWishlistStore::new(
            pool.clone(),
        )))),
        guest: testing::signed_up_account(&pool).await,
        stranger: testing::signed_up_account(&pool).await,
        pool,
        superuser,
    })
}

fn saved(listing_id: Uuid) -> SavedStay {
    SavedStay {
        listing_id,
        saved_at: None,
    }
}

fn named(name: &str) -> Draft {
    Draft {
        name: name.to_owned(),
        ..Draft::default()
    }
}

fn listing_ids(wishlist: &Wishlist) -> Vec<Uuid> {
    wishlist.stays.iter().map(|stay| stay.listing_id).collect()
}

impl World {
    async fn set_status(&self, listing_id: Uuid, status: &str) {
        sqlx::query("UPDATE app.listings SET status = $2 WHERE id = $1")
            .bind(listing_id)
            .bind(status)
            .execute(&self.superuser)
            .await
            .unwrap();
    }

    async fn count(&self, query: String, account_id: Uuid) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(query))
            .bind(account_id)
            .fetch_one(&self.superuser)
            .await
            .unwrap()
    }

    async fn listing(&self, published: bool) -> Uuid {
        let host = testing::signed_up_account(&self.pool).await;
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(self.pool.clone())))
            .create_listing(
                host,
                CreateListingInput {
                    title: "Saved House".to_owned(),
                    description: "A complete listing used by the wishlist integration test."
                        .to_owned(),
                    address: Address {
                        line1: format!("1 Saved Way {}", testing::unique_street_code()),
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
                    amenities: vec![Amenity::WIFI],
                    ..CreateListingInput::default()
                },
            )
            .await
            .expect("create listing");
        if published {
            self.set_status(listing.id, "published").await;
        }
        listing.id
    }

    async fn create(&self, owner: Uuid, name: &str, stays: &[Uuid]) -> Wishlist {
        let draft = Draft {
            stays: stays.iter().copied().map(saved).collect(),
            ..named(name)
        };
        self.service
            .save(owner, Uuid::new_v4(), draft)
            .await
            .unwrap()
            .0
    }

    async fn add(
        &self,
        owner: Uuid,
        wishlist_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Wishlist, Error> {
        self.service
            .add_stay(owner, wishlist_id, saved(listing_id))
            .await
    }

    async fn list(&self, owner: Uuid) -> Vec<Wishlist> {
        self.service.list(owner).await.unwrap()
    }
}

#[tokio::test]
async fn wishlists_are_saved_newest_first_and_stays_in_saved_order() {
    let Some(w) = new_world().await else {
        return;
    };
    let (first, second) = (w.listing(true).await, w.listing(true).await);
    let older = w.create(w.guest, "Older", &[]).await;
    let newer = w.create(w.guest, "Newer", &[]).await;
    for listing_id in [first, second, first] {
        w.add(w.guest, older.id, listing_id).await.unwrap();
    }
    let found = w.list(w.guest).await;
    assert_eq!(
        found.iter().map(|list| list.id).collect::<Vec<_>>(),
        [newer.id, older.id]
    );
    assert_eq!(listing_ids(&found[1]), [first, second]);
    assert!(found[1].stays[0].available);
    let renamed = w
        .service
        .rename(w.guest, older.id, "Renamed")
        .await
        .unwrap();
    assert_eq!(renamed.name, "Renamed");
    assert_eq!(renamed.stays.len(), 2);
}

#[tokio::test]
async fn undoing_a_removal_or_a_deletion_restores_the_old_place() {
    let Some(w) = new_world().await else {
        return;
    };
    let (first, second) = (w.listing(true).await, w.listing(true).await);
    let wishlist = w.create(w.guest, "Trip", &[]).await;
    w.create(w.guest, "Later", &[]).await;
    for listing_id in [first, second] {
        w.add(w.guest, wishlist.id, listing_id).await.unwrap();
    }
    let before = w.list(w.guest).await.remove(1);
    w.service
        .remove_stay(w.guest, wishlist.id, first)
        .await
        .unwrap();
    let restored = w
        .service
        .add_stay(
            w.guest,
            wishlist.id,
            SavedStay {
                listing_id: first,
                saved_at: Some(before.stays[0].saved_at),
            },
        )
        .await
        .unwrap();
    assert_eq!(listing_ids(&restored)[0], first);

    w.set_status(second, "draft").await;
    for _ in 0..2 {
        w.service.delete(w.guest, wishlist.id).await.unwrap();
    }
    let draft = Draft {
        name: before.name.clone(),
        created_at: Some(before.created_at),
        stays: before
            .stays
            .iter()
            .map(|stay| SavedStay {
                listing_id: stay.listing_id,
                saved_at: Some(stay.saved_at),
            })
            .collect(),
    };
    for want_created in [true, false] {
        let (_, created) = w
            .service
            .save(w.guest, wishlist.id, draft.clone())
            .await
            .unwrap();
        assert_eq!(created, want_created);
    }
    let after = w.list(w.guest).await.remove(1);
    assert_eq!(after.id, wishlist.id);
    assert_eq!(after.created_at, before.created_at);
    assert_eq!(after.stays.len(), 2);
    assert!(!after.stays[1].available);
}

#[tokio::test]
async fn only_available_listings_can_be_newly_saved() {
    let Some(w) = new_world().await else {
        return;
    };
    let wishlist = w.create(w.guest, "Trip", &[]).await;
    let draft = w.listing(false).await;
    let taken_down = w.listing(true).await;
    let published = w.listing(true).await;
    sqlx::query(
        "INSERT INTO app.listing_suspensions (listing_id, host_id, reason, paused_by)
		 SELECT id, host_id, 'Removed by the team', 'team' FROM app.listings WHERE id = $1",
    )
    .bind(taken_down)
    .execute(&w.superuser)
    .await
    .unwrap();
    for listing_id in [draft, taken_down, Uuid::new_v4()] {
        let outcome = w.add(w.guest, wishlist.id, listing_id).await;
        assert!(
            matches!(outcome, Err(Error::ListingNotFound)),
            "{listing_id}: {outcome:?}"
        );
    }
    w.add(w.guest, wishlist.id, published).await.unwrap();
    w.set_status(published, "draft").await;
    let repeated = w
        .add(w.guest, wishlist.id, published)
        .await
        .expect("a retried save must still succeed");
    assert_eq!(repeated.stays.len(), 1);
    assert!(!repeated.stays[0].available);
}

#[tokio::test]
async fn a_deleted_listing_leaves_every_wishlist() {
    let Some(w) = new_world().await else {
        return;
    };
    let listing_id = w.listing(true).await;
    w.create(w.guest, "Trip", &[listing_id]).await;
    w.set_status(listing_id, "draft").await;
    let host_id: Uuid = sqlx::query_scalar("SELECT host_id FROM app.listings WHERE id = $1")
        .bind(listing_id)
        .fetch_one(&w.superuser)
        .await
        .unwrap();
    PostgresListingStore::new(w.pool.clone())
        .delete_untouched(host_id, listing_id)
        .await
        .unwrap();
    let found = w.list(w.guest).await;
    assert_eq!(found.len(), 1);
    assert!(found[0].stays.is_empty());
}

#[tokio::test]
async fn remove_everywhere_clears_only_that_stay_for_that_owner() {
    let Some(w) = new_world().await else {
        return;
    };
    let (gone, kept) = (w.listing(true).await, w.listing(true).await);
    w.create(w.guest, "One", &[gone, kept]).await;
    w.create(w.guest, "Two", &[gone]).await;
    w.create(w.stranger, "Theirs", &[gone]).await;
    w.service.remove_everywhere(w.guest, gone).await.unwrap();
    let found = w.list(w.guest).await;
    assert!(found[0].stays.is_empty(), "{found:?}");
    assert_eq!(found[1].stays.len(), 1);
    assert_eq!(w.list(w.stranger).await[0].stays.len(), 1);
}

#[tokio::test]
async fn wishlists_are_private_to_their_owner() {
    let Some(w) = new_world().await else {
        return;
    };
    let listing_id = w.listing(true).await;
    let wishlist = w.create(w.guest, "Private", &[listing_id]).await;

    assert!(w.list(w.stranger).await.is_empty());
    assert!(matches!(
        w.service.rename(w.stranger, wishlist.id, "Taken").await,
        Err(Error::WishlistNotFound)
    ));
    assert!(matches!(
        w.add(w.stranger, wishlist.id, listing_id).await,
        Err(Error::WishlistNotFound)
    ));
    assert!(matches!(
        w.service
            .remove_stay(w.stranger, wishlist.id, listing_id)
            .await,
        Err(Error::WishlistNotFound)
    ));
    w.service.delete(w.stranger, wishlist.id).await.unwrap();
    let (own, created) = w
        .service
        .save(w.stranger, wishlist.id, named("Mine"))
        .await
        .unwrap();
    assert!(created, "the same id belongs to each account separately");
    assert!(own.stays.is_empty());
    let found = w.list(w.guest).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].name, "Private");
    assert_eq!(found[0].stays.len(), 1);

    let mut tx = db::user_tx(&w.pool, w.stranger).await.unwrap();
    let visible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.wishlist_stays WHERE account_id = $1")
            .bind(w.guest)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let deleted = sqlx::query("DELETE FROM app.wishlists WHERE account_id = $1")
        .bind(w.guest)
        .execute(&mut *tx)
        .await
        .unwrap();
    assert_eq!((visible, deleted.rows_affected()), (0, 0));
    let written = sqlx::query(
        "INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at) VALUES ($1, $2, $3, now())",
    )
    .bind(w.guest)
    .bind(wishlist.id)
    .bind(listing_id)
    .execute(&mut *tx)
    .await;
    assert!(
        written.is_err(),
        "row security let a stranger write into another account's wishlist"
    );
}

#[tokio::test]
async fn import_is_applied_once_even_when_retried() {
    let Some(w) = new_world().await else {
        return;
    };
    let (listing_id, draft) = (w.listing(true).await, w.listing(false).await);
    let existing = w.create(w.guest, "Already here", &[]).await;
    let uploads = vec![
        Upload {
            id: Uuid::new_v4(),
            name: "Newest".to_owned(),
            listing_ids: vec![listing_id, Uuid::new_v4(), draft],
        },
        Upload {
            id: Uuid::new_v4(),
            name: "Oldest".to_owned(),
            listing_ids: Vec::new(),
        },
    ];
    for _ in 0..2 {
        let all = w.service.import(w.guest, uploads.clone()).await.unwrap();
        assert_eq!(
            all.iter().map(|list| list.id).collect::<Vec<_>>(),
            [uploads[0].id, uploads[1].id, existing.id]
        );
        assert_eq!(
            listing_ids(&all[0]),
            [listing_id, draft],
            "a missing listing is dropped and a hidden one kept"
        );
    }
    w.service.delete(w.guest, uploads[1].id).await.unwrap();
    w.service
        .remove_stay(w.guest, uploads[0].id, listing_id)
        .await
        .unwrap();
    let all = w.service.import(w.guest, uploads).await.unwrap();
    assert_eq!(all.len(), 2, "a late retry must not bring back lists");
    assert_eq!(all[0].stays.len(), 1);
}

#[tokio::test]
async fn the_wishlist_limit_holds_and_a_failed_import_changes_nothing() {
    let Some(w) = new_world().await else {
        return;
    };
    sqlx::query(
        "INSERT INTO app.wishlists (account_id, id, name, created_at)
		 SELECT $1, gen_random_uuid(), 'List ' || n, now() FROM generate_series(1, $2::int) AS n",
    )
    .bind(w.guest)
    .bind(MAX_WISHLISTS as i32 - 1)
    .execute(&w.superuser)
    .await
    .unwrap();
    let race = || w.service.save(w.guest, Uuid::new_v4(), named("Race"));
    let (first, second, third, fourth) = tokio::join!(race(), race(), race(), race());
    let mut succeeded = 0;
    for outcome in [first, second, third, fourth] {
        match outcome {
            Ok(_) => succeeded += 1,
            Err(Error::TooManyWishlists) => {}
            Err(error) => panic!("{error}"),
        }
    }
    assert_eq!(succeeded, 1, "saves got past the limit");
    let full = w.list(w.guest).await.remove(0);
    w.service
        .save(w.guest, full.id, named("Still editable"))
        .await
        .unwrap();
    let upload = vec![Upload {
        id: Uuid::new_v4(),
        name: "One too many".to_owned(),
        listing_ids: Vec::new(),
    }];
    assert!(matches!(
        w.service.import(w.guest, upload.clone()).await,
        Err(Error::TooManyWishlists)
    ));
    let receipts = w
        .count(
            "SELECT count(*) FROM app.wishlist_imports WHERE account_id = $1".to_owned(),
            w.guest,
        )
        .await;
    assert_eq!(receipts, 0);
    w.service.delete(w.guest, full.id).await.unwrap();
    let all = w
        .service
        .import(w.guest, upload)
        .await
        .expect("the retry must succeed once there is room");
    assert_eq!(all.len(), MAX_WISHLISTS);
}

#[tokio::test]
async fn a_wishlist_cannot_hold_more_than_its_limit() {
    let Some(w) = new_world().await else {
        return;
    };
    let wishlist = w.create(w.guest, "Full", &[]).await;
    let (template, extra) = (w.listing(true).await, w.listing(true).await);
    sqlx::query(
        "INSERT INTO app.listings (id, host_id, title, description, address_line1, city, country_code, latitude, longitude,
			listing_type, property_type, max_guests, minimum_age_to_book, bedrooms, beds, bathrooms, status, created_at, updated_at)
		 SELECT gen_random_uuid(), host_id, title, description, 'Filler ' || gen_random_uuid(), city, country_code, latitude, longitude,
		        listing_type, property_type, max_guests, minimum_age_to_book, bedrooms, beds, bathrooms, 'published', created_at, updated_at
		 FROM app.listings, generate_series(1, $2::int) WHERE id = $1",
    )
    .bind(template)
    .bind(MAX_STAYS_PER_WISHLIST as i32 - 1)
    .execute(&w.superuser)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at)
		 SELECT $1, $2, l.id, now() FROM app.listings l
		 WHERE l.host_id = (SELECT host_id FROM app.listings WHERE id = $3)",
    )
    .bind(w.guest)
    .bind(wishlist.id)
    .bind(template)
    .execute(&w.superuser)
    .await
    .unwrap();
    assert!(matches!(
        w.add(w.guest, wishlist.id, extra).await,
        Err(Error::WishlistFull)
    ));
    w.add(w.guest, wishlist.id, template)
        .await
        .expect("a retried save on a full list must succeed");
}

#[tokio::test]
async fn a_stay_saved_while_its_wishlist_is_being_deleted_reads_as_not_found() {
    let Some(w) = new_world().await else {
        return;
    };
    let wishlist = w.create(w.guest, "Going", &[]).await;
    let listing_id = w.listing(true).await;
    let mut deletion = w.superuser.begin().await.unwrap();
    sqlx::query("DELETE FROM app.wishlists WHERE account_id = $1 AND id = $2")
        .bind(w.guest)
        .bind(wishlist.id)
        .execute(&mut *deletion)
        .await
        .unwrap();
    let service = w.service.clone();
    let guest = w.guest;
    let adding = tokio::spawn(async move {
        service
            .add_stay(guest, wishlist.id, saved(listing_id))
            .await
    });
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let blocked: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_locks WHERE NOT granted)")
                    .fetch_one(&mut *deletion)
                    .await
                    .unwrap();
            if blocked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the save never waited on the deletion");
    deletion.commit().await.unwrap();
    let outcome = adding.await.unwrap();
    assert!(
        matches!(outcome, Err(Error::WishlistNotFound)),
        "{outcome:?}"
    );
}

#[tokio::test]
async fn deleting_the_account_erases_its_wishlists() {
    let Some(w) = new_world().await else {
        return;
    };
    let listing_id = w.listing(true).await;
    w.create(w.stranger, "Theirs", &[listing_id]).await;
    w.service
        .import(
            w.guest,
            vec![Upload {
                id: Uuid::new_v4(),
                name: "Mine".to_owned(),
                listing_ids: vec![listing_id],
            }],
        )
        .await
        .unwrap();
    let deletion = PostgresAccountDeletionStore::new(w.pool.clone());
    account_deletion::Store::delete_data(&deletion, w.guest, &[])
        .await
        .expect("delete account data");
    for table in ["wishlists", "wishlist_stays", "wishlist_imports"] {
        let left = w
            .count(
                format!("SELECT count(*) FROM app.{table} WHERE account_id = $1"),
                w.guest,
            )
            .await;
        assert_eq!(left, 0, "{table}");
    }
    assert_eq!(w.list(w.stranger).await.len(), 1);
    assert!(
        w.service
            .save(w.guest, Uuid::new_v4(), named("Late"))
            .await
            .is_err(),
        "a deleted account must not gain a wishlist"
    );
}

#[tokio::test]
async fn the_all_zero_id_names_no_wishlist() {
    let Some(w) = new_world().await else {
        return;
    };
    let listing_id = w.listing(true).await;
    w.create(w.guest, "Newest", &[listing_id]).await;

    assert!(matches!(
        w.service.rename(w.guest, Uuid::nil(), "Renamed").await,
        Err(Error::WishlistNotFound)
    ));
    assert!(matches!(
        w.add(w.guest, Uuid::nil(), listing_id).await,
        Err(Error::WishlistNotFound)
    ));
    assert!(matches!(
        w.service
            .remove_stay(w.guest, Uuid::nil(), listing_id)
            .await,
        Err(Error::WishlistNotFound)
    ));
}

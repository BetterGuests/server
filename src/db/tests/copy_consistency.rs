use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::{db, testing};

async fn new_listing(pool: &PgPool, owner: Uuid) -> Uuid {
    ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            owner,
            CreateListingInput {
                title: "Copy Check House".to_owned(),
                description: "A listing used by the copied-column integration test.".to_owned(),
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
                amenities: vec![Amenity::WIFI],
                ..CreateListingInput::default()
            },
        )
        .await
        .expect("create listing")
        .id
}

async fn update_as(
    pool: &PgPool,
    actor: Uuid,
    query: &'static str,
    ids: &[Uuid],
) -> Result<u64, sqlx::Error> {
    let mut tx = db::user_tx(pool, actor).await?;
    let mut statement = sqlx::query(query);
    for id in ids {
        statement = statement.bind(*id);
    }
    let affected = statement.execute(&mut *tx).await?.rows_affected();
    tx.commit().await?;
    Ok(affected)
}

fn assert_refused_by_row_security(result: Result<u64, sqlx::Error>) {
    let error = result.expect_err("expected a row-level security refusal");
    assert_eq!(db::error_code(&error).as_deref(), Some("42501"), "{error}");
}

#[tokio::test]
async fn a_host_cannot_move_an_arrival_guide_onto_another_hosts_listing() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(admin) = testing::superuser_pool().await else {
        return;
    };
    let host_id = testing::signed_up_account(&pool).await;
    let other_host_id = testing::signed_up_account(&pool).await;
    let own = new_listing(&pool, host_id).await;
    let theirs = new_listing(&pool, other_host_id).await;
    sqlx::query(
        "INSERT INTO app.listing_arrival_guides (listing_id, host_id, entry_instructions, updated_at) VALUES ($1, $2, 'Lockbox by the door', now())",
    )
    .bind(own)
    .bind(host_id)
    .execute(&admin)
    .await
    .unwrap();

    assert_refused_by_row_security(
        update_as(
            &pool,
            host_id,
            "UPDATE app.listing_arrival_guides SET listing_id = $1 WHERE listing_id = $2",
            &[theirs, own],
        )
        .await,
    );
    let edited = update_as(
        &pool,
        host_id,
        "UPDATE app.listing_arrival_guides SET entry_instructions = 'Code is 1234' WHERE listing_id = $1",
        &[own],
    )
    .await
    .expect("host can no longer edit their own guide");
    assert_eq!(edited, 1);
}

#[tokio::test]
async fn an_account_cannot_attach_its_name_to_someone_elses_verification() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(admin) = testing::superuser_pool().await else {
        return;
    };
    let guest_id = testing::signed_up_account(&pool).await;
    let other_guest_id = testing::signed_up_account(&pool).await;
    let (mine, theirs) = (Uuid::new_v4(), Uuid::new_v4());
    sqlx::query(
        "INSERT INTO app.identity_verifications (id, account_id, persona_inquiry_id, status) VALUES ($1, $2, $3, 'completed'), ($4, $5, $6, 'completed')",
    )
    .bind(mine)
    .bind(guest_id)
    .bind(format!("inq_{}", Uuid::new_v4()))
    .bind(theirs)
    .bind(other_guest_id)
    .bind(format!("inq_{}", Uuid::new_v4()))
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO app.identity_names (verification_id, account_id, first_name, middle_name, last_name, suffix, verified_at) VALUES ($1, $2, 'Test', '', 'Guest', '', now())",
    )
    .bind(mine)
    .bind(guest_id)
    .execute(&admin)
    .await
    .unwrap();

    assert_refused_by_row_security(
        update_as(
            &pool,
            guest_id,
            "UPDATE app.identity_names SET verification_id = $1 WHERE verification_id = $2",
            &[theirs, mine],
        )
        .await,
    );
}

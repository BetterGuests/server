use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{Error, Stay, Store, Wishlist};
use crate::db;

const ENSURE_ACCOUNT: &str =
    "INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING";

const FOREIGN_KEY_VIOLATION_CODE: &str = "23503";
const CHECK_VIOLATION_CODE: &str = "23514";

const WISHLISTS_CONSTRAINT: &str = "wishlists_per_account";
const IMPORTS_CONSTRAINT: &str = "wishlist_imports_per_account";
const STAYS_CONSTRAINT: &str = "wishlist_stays_per_wishlist";
const LISTING_CONSTRAINT: &str = "wishlist_stays_listing_id_fkey";
const OWN_LIST_CONSTRAINT: &str = "wishlist_stays_account_id_wishlist_id_fkey";

macro_rules! available_listing {
    ($listing:literal) => {
        concat!(
            "EXISTS (
	SELECT 1 FROM app.listings l
	WHERE l.id = ",
            $listing,
            " AND l.status = 'published' AND NOT app.listing_taken_down(l.id))"
        )
    };
}

#[derive(Clone)]
pub struct PostgresWishlistStore {
    pool: PgPool,
}

impl PostgresWishlistStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn owner_tx(&self, owner_id: Uuid, operation: &'static str) -> Result<db::Tx, Error> {
        db::user_tx(&self.pool, owner_id)
            .await
            .map_err(failed(operation))
    }
}

fn translate(context: String, error: sqlx::Error) -> Error {
    let code = db::error_code(&error);
    let constraint = db::constraint(&error);
    match (code.as_deref(), constraint) {
        (Some(CHECK_VIOLATION_CODE), Some(WISHLISTS_CONSTRAINT | IMPORTS_CONSTRAINT)) => {
            Error::TooManyWishlists
        }
        (Some(CHECK_VIOLATION_CODE), Some(STAYS_CONSTRAINT)) => Error::WishlistFull,
        (Some(FOREIGN_KEY_VIOLATION_CODE), Some(LISTING_CONSTRAINT)) => Error::ListingNotFound,
        (Some(FOREIGN_KEY_VIOLATION_CODE), Some(OWN_LIST_CONSTRAINT)) => Error::WishlistNotFound,
        _ => Error::Database(context, error),
    }
}

fn failed(operation: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |error| translate(operation.to_owned(), error)
}

fn step(operation: &'static str, part: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |error| translate(format!("{operation}: {part}"), error)
}

async fn commit(tx: db::Tx, operation: &'static str) -> Result<(), Error> {
    tx.commit().await.map_err(failed(operation))
}

async fn ensure_account(
    connection: &mut PgConnection,
    owner_id: Uuid,
    operation: &'static str,
) -> Result<(), Error> {
    sqlx::query(ENSURE_ACCOUNT)
        .bind(owner_id)
        .execute(connection)
        .await
        .map_err(step(operation, "ensure account"))?;
    Ok(())
}

async fn insert_wishlist(
    connection: &mut PgConnection,
    owner_id: Uuid,
    wishlist: &Wishlist,
    operation: &'static str,
) -> Result<bool, Error> {
    let inserted = sqlx::query(
        "INSERT INTO app.wishlists (account_id, id, name, created_at) VALUES ($1, $2, $3, $4)
		 ON CONFLICT (account_id, id) DO NOTHING",
    )
    .bind(owner_id)
    .bind(wishlist.id)
    .bind(&wishlist.name)
    .bind(wishlist.created_at)
    .execute(connection)
    .await
    .map_err(step(operation, "insert wishlist"))?;
    Ok(inserted.rows_affected() == 1)
}

async fn insert_stays(
    connection: &mut PgConnection,
    owner_id: Uuid,
    wishlist_id: Uuid,
    stays: &[Stay],
    operation: &'static str,
) -> Result<(), Error> {
    if stays.is_empty() {
        return Ok(());
    }
    let listing_ids: Vec<Uuid> = stays.iter().map(|stay| stay.listing_id).collect();
    let saved_at: Vec<DateTime<Utc>> = stays.iter().map(|stay| stay.saved_at).collect();
    sqlx::query(
        "INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at)
		 SELECT $1, $2, uploaded.listing_id, uploaded.saved_at
		 FROM unnest($3::uuid[], $4::timestamptz[]) AS uploaded (listing_id, saved_at)
		 WHERE app.listing_exists(uploaded.listing_id)
		 ON CONFLICT (account_id, wishlist_id, listing_id) DO NOTHING",
    )
    .bind(owner_id)
    .bind(wishlist_id)
    .bind(listing_ids)
    .bind(saved_at)
    .execute(connection)
    .await
    .map_err(step(operation, "insert wishlist stays"))?;
    Ok(())
}

async fn select_wishlist(
    connection: &mut PgConnection,
    owner_id: Uuid,
    wishlist_id: Uuid,
    operation: &'static str,
) -> Result<Wishlist, Error> {
    let only = Some(wishlist_id).filter(|id| !id.is_nil());
    select_wishlists(connection, owner_id, only, operation)
        .await?
        .into_iter()
        .next()
        .ok_or(Error::WishlistNotFound)
}

async fn select_wishlists(
    connection: &mut PgConnection,
    owner_id: Uuid,
    only: Option<Uuid>,
    operation: &'static str,
) -> Result<Vec<Wishlist>, Error> {
    let rows = sqlx::query(
        "SELECT id, name, created_at FROM app.wishlists
		 WHERE account_id = $1 AND ($2::uuid IS NULL OR id = $2)
		 ORDER BY created_at DESC, id",
    )
    .bind(owner_id)
    .bind(only)
    .fetch_all(&mut *connection)
    .await
    .map_err(step(operation, "query wishlists"))?;
    let mut found = rows
        .iter()
        .map(|row| {
            Ok(Wishlist {
                id: row.try_get(0)?,
                name: row.try_get(1)?,
                created_at: row.try_get(2)?,
                stays: Vec::new(),
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(step(operation, "read wishlists"))?;
    if !found.is_empty() {
        attach_stays(connection, owner_id, only, &mut found, operation).await?;
    }
    Ok(found)
}

async fn attach_stays(
    connection: &mut PgConnection,
    owner_id: Uuid,
    only: Option<Uuid>,
    wishlists: &mut [Wishlist],
    operation: &'static str,
) -> Result<(), Error> {
    let position: HashMap<Uuid, usize> = wishlists
        .iter()
        .enumerate()
        .map(|(index, wishlist)| (wishlist.id, index))
        .collect();
    let rows = sqlx::query(concat!(
        "SELECT s.wishlist_id, s.listing_id, s.saved_at, ",
        available_listing!("s.listing_id"),
        "
		 FROM app.wishlist_stays s
		 WHERE s.account_id = $1 AND ($2::uuid IS NULL OR s.wishlist_id = $2)
		 ORDER BY s.saved_at, s.listing_id"
    ))
    .bind(owner_id)
    .bind(only)
    .fetch_all(connection)
    .await
    .map_err(step(operation, "query wishlist stays"))?;
    for row in &rows {
        let (wishlist_id, stay) = read_stay(row).map_err(step(operation, "scan wishlist stay"))?;
        if let Some(index) = position.get(&wishlist_id) {
            wishlists[*index].stays.push(stay);
        }
    }
    Ok(())
}

fn read_stay(row: &sqlx::postgres::PgRow) -> Result<(Uuid, Stay), sqlx::Error> {
    Ok((
        row.try_get(0)?,
        Stay {
            listing_id: row.try_get(1)?,
            saved_at: row.try_get(2)?,
            available: row.try_get(3)?,
        },
    ))
}

#[async_trait]
impl Store for PostgresWishlistStore {
    async fn list(&self, owner_id: Uuid) -> Result<Vec<Wishlist>, Error> {
        const OPERATION: &str = "list wishlists";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        let found = select_wishlists(&mut tx, owner_id, None, OPERATION).await?;
        commit(tx, OPERATION).await?;
        Ok(found)
    }

    async fn save(&self, owner_id: Uuid, wishlist: Wishlist) -> Result<(Wishlist, bool), Error> {
        const OPERATION: &str = "save wishlist";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        ensure_account(&mut tx, owner_id, OPERATION).await?;
        let created = insert_wishlist(&mut tx, owner_id, &wishlist, OPERATION).await?;
        if !created {
            sqlx::query("UPDATE app.wishlists SET name = $3 WHERE account_id = $1 AND id = $2")
                .bind(owner_id)
                .bind(wishlist.id)
                .bind(&wishlist.name)
                .execute(&mut *tx)
                .await
                .map_err(step(OPERATION, "update wishlist"))?;
        }
        insert_stays(&mut tx, owner_id, wishlist.id, &wishlist.stays, OPERATION).await?;
        let saved = select_wishlist(&mut tx, owner_id, wishlist.id, OPERATION).await?;
        commit(tx, OPERATION).await?;
        Ok((saved, created))
    }

    async fn rename(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        name: &str,
    ) -> Result<Wishlist, Error> {
        const OPERATION: &str = "rename wishlist";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        sqlx::query("UPDATE app.wishlists SET name = $3 WHERE account_id = $1 AND id = $2")
            .bind(owner_id)
            .bind(wishlist_id)
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(failed(OPERATION))?;
        let renamed = select_wishlist(&mut tx, owner_id, wishlist_id, OPERATION).await?;
        commit(tx, OPERATION).await?;
        Ok(renamed)
    }

    async fn delete(&self, owner_id: Uuid, wishlist_id: Uuid) -> Result<(), Error> {
        const OPERATION: &str = "delete wishlist";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        sqlx::query("DELETE FROM app.wishlists WHERE account_id = $1 AND id = $2")
            .bind(owner_id)
            .bind(wishlist_id)
            .execute(&mut *tx)
            .await
            .map_err(failed(OPERATION))?;
        commit(tx, OPERATION).await
    }

    async fn add_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        stay: Stay,
    ) -> Result<Wishlist, Error> {
        const OPERATION: &str = "save stay";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        select_wishlist(&mut tx, owner_id, wishlist_id, OPERATION).await?;
        sqlx::query(concat!(
            "INSERT INTO app.wishlist_stays (account_id, wishlist_id, listing_id, saved_at)
			 SELECT $1, $2, $3, $4
			 WHERE ",
            available_listing!("$3"),
            "
			 ON CONFLICT (account_id, wishlist_id, listing_id) DO NOTHING"
        ))
        .bind(owner_id)
        .bind(wishlist_id)
        .bind(stay.listing_id)
        .bind(stay.saved_at)
        .execute(&mut *tx)
        .await
        .map_err(failed(OPERATION))?;
        let updated = select_wishlist(&mut tx, owner_id, wishlist_id, OPERATION).await?;
        if !updated
            .stays
            .iter()
            .any(|saved| saved.listing_id == stay.listing_id)
        {
            return Err(Error::ListingNotFound);
        }
        commit(tx, OPERATION).await?;
        Ok(updated)
    }

    async fn remove_stay(
        &self,
        owner_id: Uuid,
        wishlist_id: Uuid,
        listing_id: Uuid,
    ) -> Result<(), Error> {
        const OPERATION: &str = "remove stay";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        select_wishlist(&mut tx, owner_id, wishlist_id, OPERATION).await?;
        sqlx::query(
            "DELETE FROM app.wishlist_stays WHERE account_id = $1 AND wishlist_id = $2 AND listing_id = $3",
        )
        .bind(owner_id)
        .bind(wishlist_id)
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .map_err(failed(OPERATION))?;
        commit(tx, OPERATION).await
    }

    async fn remove_everywhere(&self, owner_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        const OPERATION: &str = "remove stay from every wishlist";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        sqlx::query("DELETE FROM app.wishlist_stays WHERE account_id = $1 AND listing_id = $2")
            .bind(owner_id)
            .bind(listing_id)
            .execute(&mut *tx)
            .await
            .map_err(failed(OPERATION))?;
        commit(tx, OPERATION).await
    }

    async fn import(
        &self,
        owner_id: Uuid,
        wishlists: Vec<Wishlist>,
    ) -> Result<Vec<Wishlist>, Error> {
        const OPERATION: &str = "import wishlists";
        let mut tx = self.owner_tx(owner_id, OPERATION).await?;
        ensure_account(&mut tx, owner_id, OPERATION).await?;
        for wishlist in &wishlists {
            let receipt = sqlx::query(
                "INSERT INTO app.wishlist_imports (account_id, wishlist_id) VALUES ($1, $2)
				 ON CONFLICT (account_id, wishlist_id) DO NOTHING",
            )
            .bind(owner_id)
            .bind(wishlist.id)
            .execute(&mut *tx)
            .await
            .map_err(step(OPERATION, "record import"))?;
            if receipt.rows_affected() == 0 {
                continue;
            }
            insert_wishlist(&mut tx, owner_id, wishlist, OPERATION).await?;
            insert_stays(&mut tx, owner_id, wishlist.id, &wishlist.stays, OPERATION).await?;
        }
        let all = select_wishlists(&mut tx, owner_id, None, OPERATION).await?;
        commit(tx, OPERATION).await?;
        Ok(all)
    }
}

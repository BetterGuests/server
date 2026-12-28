use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;

use super::service::{
    ListingService, MAX_NIGHTLY_CENTS, MAX_PHOTOS, MIN_NIGHTLY_CENTS, MIN_PUBLISH_PHOTOS,
    keep_on_platform, valid_photo_key, validate_guests, validate_rooms, validate_words,
};
use super::store::{
    MAX_HOST_LISTINGS, POSITION_SHIFT_DURING_REORDER, PostgresListingStore, failed,
    lock_owned_listing,
};
use super::{Error, ListingPhoto, ListingStatus};
use crate::db;

pub const MIN_SYNCED_PHOTOS: usize = MIN_PUBLISH_PHOTOS as usize;
const MAX_PHOTOS_DURING_SYNC: usize = MAX_PHOTOS * 2;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ListingDetails {
    pub title: String,
    pub description: String,
    pub max_guests: i64,
    pub bedrooms: i64,
    pub beds: i64,
    pub bathrooms: f64,
    pub nightly_cents: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostListingDetails {
    pub id: Uuid,
    pub status: ListingStatus,
    pub line1: String,
    pub city: String,
    pub region: String,
    pub photo_count: usize,
    pub details: ListingDetails,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlacedPhoto {
    Added(Uuid),
    AlreadyThere(Uuid),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PhotoSettlement {
    pub remove: Vec<Uuid>,
    pub first: Vec<Uuid>,
    pub undoing: bool,
}

#[async_trait]
pub trait ListingSyncStore: Send + Sync {
    async fn details_for_host(&self, host_id: Uuid) -> Result<Vec<HostListingDetails>, Error>;
    async fn overwrite_details(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        details: &ListingDetails,
    ) -> Result<(), Error>;
    async fn add_synced_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo: &ListingPhoto,
        most: usize,
    ) -> Result<(), Error>;
    async fn settle_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        settlement: &PhotoSettlement,
    ) -> Result<Vec<String>, Error>;
}

pub fn is_nightly_price(cents: i64) -> bool {
    (MIN_NIGHTLY_CENTS..=MAX_NIGHTLY_CENTS).contains(&cents)
}

impl ListingService {
    pub(super) fn syncing(&self) -> Result<&dyn ListingSyncStore, Error> {
        self.store
            .syncer()
            .ok_or_else(|| Error::Other("listing store cannot sync".into()))
    }

    pub async fn details_for_host(&self, host_id: Uuid) -> Result<Vec<HostListingDetails>, Error> {
        self.syncing()?.details_for_host(host_id).await
    }

    pub async fn overwrite_details(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        details: &ListingDetails,
    ) -> Result<(), Error> {
        validate_words(&details.title, &details.description)?;
        keep_on_platform(&[&details.title, &details.description])?;
        validate_guests(details.max_guests)?;
        validate_rooms(details.bedrooms, details.beds, details.bathrooms)?;
        if details
            .nightly_cents
            .is_some_and(|cents| !is_nightly_price(cents))
        {
            return Err(Error::InvalidPrice);
        }
        self.syncing()?
            .overwrite_details(host_id, listing_id, details)
            .await
    }

    pub async fn sync_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        data: Vec<u8>,
    ) -> Result<PlacedPhoto, Error> {
        self.store_copy(
            host_id,
            listing_id,
            content_type,
            data,
            MAX_PHOTOS_DURING_SYNC,
        )
        .await
    }

    pub async fn listed_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Vec<ListingPhoto>, Error> {
        Ok(self.media()?.setup(host_id, listing_id).await?.photos)
    }

    pub async fn checked_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
    ) -> Result<Vec<ListingPhoto>, Error> {
        self.screen_pending_photos(host_id, listing_id).await?;
        self.listed_photos(host_id, listing_id).await
    }

    pub async fn settle_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        settlement: &PhotoSettlement,
    ) -> Result<(), Error> {
        let keys = self
            .syncing()?
            .settle_photos(host_id, listing_id, settlement)
            .await?;
        for key in keys.iter().filter(|key| valid_photo_key(key, listing_id)) {
            self.discard(key).await;
        }
        Ok(())
    }
}

#[async_trait]
impl ListingSyncStore for PostgresListingStore {
    async fn details_for_host(&self, host_id: Uuid) -> Result<Vec<HostListingDetails>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        let rows = sqlx::query(
            "
			SELECT id, status, coalesce(address_line1, ''), city, coalesce(region, ''), title, description,
			       max_guests, bedrooms, beds, bathrooms::float8, nightly_price_cents,
			       (SELECT count(*) FROM app.listing_photos p WHERE p.listing_id = listings.id)
			FROM app.listings
			WHERE host_id = $1 AND archived_at IS NULL
			ORDER BY created_at DESC, id
			LIMIT $2",
        )
        .bind(host_id)
        .bind(MAX_HOST_LISTINGS)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("list host listing details"))?;
        tx.commit().await?;
        rows.iter()
            .map(|row| {
                Ok(HostListingDetails {
                    id: row.try_get(0)?,
                    status: row.try_get::<String, _>(1)?.into(),
                    line1: row.try_get(2)?,
                    city: row.try_get(3)?,
                    region: row.try_get(4)?,
                    details: ListingDetails {
                        title: row.try_get(5)?,
                        description: row.try_get(6)?,
                        max_guests: row.try_get::<i32, _>(7)?.into(),
                        bedrooms: row.try_get::<i32, _>(8)?.into(),
                        beds: row.try_get::<i32, _>(9)?.into(),
                        bathrooms: row.try_get(10)?,
                        nightly_cents: row.try_get::<Option<i32>, _>(11)?.map(i64::from),
                    },
                    photo_count: usize::try_from(row.try_get::<i64, _>(12)?).unwrap_or_default(),
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(failed("read host listing details"))
    }

    async fn overwrite_details(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        details: &ListingDetails,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        lock_owned_listing(&mut tx, host_id, listing_id).await?;
        sqlx::query(
            "
			UPDATE app.listings SET
				title = $2, description = $3, max_guests = $4, bedrooms = $5, beds = $6,
				bathrooms = $7, nightly_price_cents = coalesce($8, nightly_price_cents),
				updated_at = now()
			WHERE id = $1",
        )
        .bind(listing_id)
        .bind(&details.title)
        .bind(&details.description)
        .bind(details.max_guests)
        .bind(details.bedrooms)
        .bind(details.beds)
        .bind(details.bathrooms)
        .bind(details.nightly_cents)
        .execute(&mut *tx)
        .await
        .map_err(failed("overwrite listing details"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn add_synced_photo(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        photo: &ListingPhoto,
        most: usize,
    ) -> Result<(), Error> {
        self.add_photo_within(host_id, listing_id, photo, most)
            .await
    }

    async fn settle_photos(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        settlement: &PhotoSettlement,
    ) -> Result<Vec<String>, Error> {
        let mut tx = db::user_tx(&self.pool, host_id).await?;
        let status = lock_owned_listing(&mut tx, host_id, listing_id).await?;
        let keys: Vec<String> = sqlx::query_scalar(
            "DELETE FROM app.listing_photos WHERE listing_id = $1 AND id = ANY($2) RETURNING object_key",
        )
        .bind(listing_id)
        .bind(&settlement.remove)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("delete replaced listing photos"))?;
        if status == ListingStatus::PUBLISHED && !settlement.undoing {
            let remaining: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM app.listing_photos WHERE listing_id = $1 AND screening = 'passed'",
            )
            .bind(listing_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("count listing photos"))?;
            if remaining < MIN_PUBLISH_PHOTOS {
                return Err(Error::LastPhoto);
            }
        }
        sqlx::query("UPDATE app.listing_photos SET position = position + $2 WHERE listing_id = $1")
            .bind(listing_id)
            .bind(POSITION_SHIFT_DURING_REORDER)
            .execute(&mut *tx)
            .await
            .map_err(failed("make room to reorder listing photos"))?;
        sqlx::query(
            "
			UPDATE app.listing_photos AS photo SET position = ordered.position - 1
			FROM (
				SELECT id, row_number() OVER (ORDER BY array_position($2, id) NULLS LAST, position) AS position
				FROM app.listing_photos WHERE listing_id = $1
			) AS ordered
			WHERE photo.id = ordered.id",
        )
        .bind(listing_id)
        .bind(&settlement.first)
        .execute(&mut *tx)
        .await
        .map_err(failed("order synced listing photos"))?;
        tx.commit().await?;
        Ok(keys)
    }
}

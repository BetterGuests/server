use async_trait::async_trait;
use sqlx::PgPool;
use uuid::Uuid;

use super::{Error, Store, WaitingPhoto};
use crate::db;
use crate::listings::{PhotoRefusal, PhotoScreening};

const WAITING_LIMIT: i64 = 200;

pub struct PostgresPhotoReviewStore {
    pool: PgPool,
}

impl PostgresPhotoReviewStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn context(message: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(message, error)
}

#[async_trait]
impl Store for PostgresPhotoReviewStore {
    async fn waiting(&self, admin_id: Uuid) -> Result<Vec<WaitingPhoto>, Error> {
        let failed = context("list photos to review");
        let mut tx = db::user_tx(&self.pool, admin_id).await.map_err(&failed)?;
        let rows: Vec<(Uuid, Uuid, String, String, bool, String)> = sqlx::query_as(
            "SELECT p.id, l.id, l.title, l.city, l.host_id = $1, p.object_key
			 FROM app.listing_photos p
			 JOIN app.listings l ON l.id = p.listing_id
			 WHERE p.screening = 'review'
			 ORDER BY l.created_at, l.id, p.position
			 LIMIT $2",
        )
        .bind(admin_id)
        .bind(WAITING_LIMIT)
        .fetch_all(&mut *tx)
        .await
        .map_err(&failed)?;
        tx.commit().await.map_err(&failed)?;
        Ok(rows
            .into_iter()
            .map(
                |(id, listing_id, listing_title, city, own, object_key)| WaitingPhoto {
                    id,
                    listing_id,
                    listing_title,
                    city,
                    own,
                    object_key,
                    url: String::new(),
                },
            )
            .collect())
    }

    async fn decide(
        &self,
        admin_id: Uuid,
        photo_id: Uuid,
        refusal: Option<&PhotoRefusal>,
    ) -> Result<(), Error> {
        let failed = context("review listing photo");
        let screening = match refusal {
            Some(_) => PhotoScreening::REFUSED,
            None => PhotoScreening::PASSED,
        };
        let mut tx = db::user_tx(&self.pool, admin_id).await.map_err(&failed)?;
        let updated = sqlx::query(
            "UPDATE app.listing_photos p SET screening = $2, refusal = $3
			 FROM app.listings l
			 WHERE p.id = $1 AND p.screening = 'review'
			   AND l.id = p.listing_id AND l.host_id <> $4",
        )
        .bind(photo_id)
        .bind(screening.as_str())
        .bind(refusal.map(|refusal| refusal.as_str()))
        .bind(admin_id)
        .execute(&mut *tx)
        .await
        .map_err(&failed)?;
        if updated.rows_affected() == 0 {
            return Err(Error::NotFound);
        }
        tx.commit().await.map_err(&failed)
    }
}

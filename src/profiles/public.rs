use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Serialize, Serializer};
use sqlx::Row;
use uuid::Uuid;

use super::{Error, PostgresProfileStore, VerificationChecker};
use crate::db;
use crate::web;

const MAX_PUBLIC_REVIEWS: i32 = 100;
const MISSING_NAME: &str = "Guest";
const MISSING_HOST_NAME: &str = "Host";
const HOST_AUTHOR_ROLE: &str = "host";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicReview {
    pub id: Uuid,
    pub author_role: String,
    pub author_name: String,
    pub rating: i64,
    pub comment: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PublicReviews {
    pub count: i64,
    #[serde(serialize_with = "shortest_number")]
    pub average: f64,
    pub reviews: Vec<PublicReview>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PublicProfile {
    pub id: Uuid,
    pub name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub avatar_url: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub member_since: DateTime<Utc>,
    pub verified: bool,
    pub listing_ids: Vec<Uuid>,
    pub guest_reviews: PublicReviews,
}

pub(super) fn shortest_number<S: Serializer>(
    value: &f64,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    if value.fract() == 0.0 && value.abs() < 1e15 {
        serializer.serialize_i64(*value as i64)
    } else {
        serializer.serialize_f64(*value)
    }
}

#[async_trait]
pub trait PublicStore: Send + Sync {
    async fn public_profile(
        &self,
        user_id: Uuid,
        review_limit: i32,
    ) -> Result<PublicProfile, Error>;
}

#[async_trait]
pub trait PublicReader: Send + Sync {
    async fn public(&self, user_id: Uuid) -> Result<PublicProfile, Error>;
}

pub struct PublicProfileService {
    store: Arc<dyn PublicStore>,
    verified: Option<Arc<dyn VerificationChecker>>,
}

impl PublicProfileService {
    pub fn new(
        store: Arc<dyn PublicStore>,
        verified: Option<Arc<dyn VerificationChecker>>,
    ) -> Self {
        Self { store, verified }
    }

    pub async fn public(&self, user_id: Uuid) -> Result<PublicProfile, Error> {
        let mut profile = self
            .store
            .public_profile(user_id, MAX_PUBLIC_REVIEWS)
            .await?;
        if profile.name.is_empty() {
            profile.name = MISSING_NAME.to_owned();
        }
        for review in &mut profile.guest_reviews.reviews {
            review.author_role = HOST_AUTHOR_ROLE.to_owned();
            if review.author_name.is_empty() {
                review.author_name = MISSING_HOST_NAME.to_owned();
            }
        }
        if let Some(verified) = &self.verified {
            let current = verified
                .current_verification_id(user_id)
                .await
                .map_err(Error::Verification)?;
            profile.verified = current.is_some();
        }
        Ok(profile)
    }
}

#[async_trait]
impl PublicReader for PublicProfileService {
    async fn public(&self, user_id: Uuid) -> Result<PublicProfile, Error> {
        PublicProfileService::public(self, user_id).await
    }
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

#[async_trait]
impl PublicStore for PostgresProfileStore {
    async fn public_profile(
        &self,
        user_id: Uuid,
        review_limit: i32,
    ) -> Result<PublicProfile, Error> {
        let load = failed("load public profile");
        let mut tx = db::public_tx(&self.pool).await.map_err(&load)?;
        let (name, avatar_url, member_since): (String, String, DateTime<Utc>) = sqlx::query_as(
            "SELECT display_name, avatar_url, member_since FROM app.public_profile($1)",
        )
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(&load)?
        .ok_or(Error::ProfileNotFound)?;
        let listing_ids = sqlx::query_scalar(
            "SELECT l.id FROM app.listings l
             WHERE l.host_id = $1 AND l.status = 'published' AND NOT app.listing_taken_down(l.id)
             ORDER BY l.created_at DESC, l.id",
        )
        .bind(user_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("load public profile: list profile listings"))?;
        let rows = sqlx::query(
            "SELECT id, author_name, rating, comment, created_at, total, average
             FROM app.public_guest_reviews($1, $2)",
        )
        .bind(user_id)
        .bind(review_limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("load public profile: list profile reviews"))?;
        let mut guest_reviews = PublicReviews::default();
        let read = failed("load public profile: read profile review");
        for row in rows {
            guest_reviews.reviews.push(PublicReview {
                id: row.try_get(0).map_err(&read)?,
                author_role: String::new(),
                author_name: row.try_get(1).map_err(&read)?,
                rating: row.try_get::<i32, _>(2).map_err(&read)?.into(),
                comment: row.try_get(3).map_err(&read)?,
                created_at: row.try_get(4).map_err(&read)?,
            });
            guest_reviews.count = row.try_get::<i32, _>(5).map_err(&read)?.into();
            guest_reviews.average = row.try_get(6).map_err(&read)?;
        }
        tx.commit().await.map_err(&load)?;
        Ok(PublicProfile {
            id: user_id,
            name,
            avatar_url,
            member_since,
            verified: false,
            listing_ids,
            guest_reviews,
        })
    }
}

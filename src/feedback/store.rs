use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{Entry, Error, Item, Screenshot, Store};
use crate::db;

pub struct PostgresFeedbackStore {
    pool: PgPool,
}

impl PostgresFeedbackStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn context(message: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(message, error)
}

async fn ensure_account(
    connection: &mut PgConnection,
    account_id: Uuid,
) -> Result<(), sqlx::Error> {
    sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
        .bind(account_id)
        .execute(connection)
        .await?;
    Ok(())
}

fn item(row: &PgRow) -> Result<Item, sqlx::Error> {
    Ok(Item {
        id: row.try_get(0)?,
        sender_name: row.try_get(1)?,
        kind: row.try_get(2)?,
        step: row.try_get(3)?,
        message: row.try_get(4)?,
        platform: row.try_get(5)?,
        page: row.try_get(6)?,
        has_screenshot: row.try_get(7)?,
        created_at: row.try_get(8)?,
        resolved_at: row.try_get(9)?,
    })
}

#[async_trait]
impl Store for PostgresFeedbackStore {
    async fn create(&self, entry: &Entry) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, entry.sender_id)
            .await
            .map_err(context("send feedback"))?;
        ensure_account(&mut tx, entry.sender_id)
            .await
            .map_err(context("send feedback: ensure account"))?;
        let screenshot =
            (!entry.screenshot_type.is_empty()).then_some(entry.submission.screenshot.as_slice());
        sqlx::query(
            "INSERT INTO app.feedback
			   (id, account_id, sender_name, kind, step, message, platform, page, screenshot, screenshot_type, created_at)
			 VALUES ($1, $2,
			   left(COALESCE((SELECT NULLIF(n.display_name, '') FROM app.account_names n WHERE n.account_id = $2), 'Member'), 200),
			   $3, $4, $5, $6, $7, $8, NULLIF($9, ''), $10)",
        )
        .bind(entry.id)
        .bind(entry.sender_id)
        .bind(&entry.submission.kind)
        .bind(&entry.submission.step)
        .bind(&entry.submission.message)
        .bind(&entry.submission.platform)
        .bind(&entry.submission.page)
        .bind(screenshot)
        .bind(entry.screenshot_type)
        .bind(entry.created_at)
        .execute(&mut *tx)
        .await
        .map_err(context("send feedback: insert feedback"))?;
        tx.commit().await.map_err(context("send feedback"))
    }

    async fn list(&self, admin_id: Uuid, open: bool, limit: i64) -> Result<Vec<Item>, Error> {
        let items = async {
            let mut tx = db::user_tx(&self.pool, admin_id).await?;
            let rows = sqlx::query(
                "SELECT id, sender_name, kind, step, message, platform, page, screenshot IS NOT NULL,
			        created_at, resolved_at
			 FROM app.feedback
			 WHERE (resolved_at IS NULL) = $1
			 ORDER BY resolved_at DESC, created_at DESC, id
			 LIMIT $2",
            )
            .bind(open)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await?;
            let items = rows.iter().map(item).collect::<Result<Vec<_>, _>>()?;
            tx.commit().await?;
            Ok(items)
        };
        items
            .await
            .map_err(context("list feedback: select feedback"))
    }

    async fn screenshot(&self, admin_id: Uuid, feedback_id: Uuid) -> Result<Screenshot, Error> {
        let found = async {
            let mut tx = db::user_tx(&self.pool, admin_id).await?;
            let found: Option<(String, Vec<u8>)> = sqlx::query_as(
                "SELECT screenshot_type, screenshot FROM app.feedback WHERE id = $1 AND screenshot IS NOT NULL",
            )
            .bind(feedback_id)
            .fetch_optional(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(found)
        };
        let (content_type, data) = found
            .await
            .map_err(context("read screenshot: select screenshot"))?
            .ok_or(Error::FeedbackNotFound)?;
        Ok(Screenshot { content_type, data })
    }

    async fn resolve(
        &self,
        admin_id: Uuid,
        feedback_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, admin_id)
            .await
            .map_err(context("resolve feedback"))?;
        ensure_account(&mut tx, admin_id)
            .await
            .map_err(context("resolve feedback: ensure account"))?;
        let updated = sqlx::query(
            "UPDATE app.feedback SET resolved_by = $2, resolved_at = $3 WHERE id = $1 AND resolved_at IS NULL",
        )
        .bind(feedback_id)
        .bind(admin_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(context("resolve feedback: update feedback"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::FeedbackNotFound);
        }
        tx.commit().await.map_err(context("resolve feedback"))
    }
}

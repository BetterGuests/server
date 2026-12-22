use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::{
    Block, DueFeed, Error, Feed, MAX_FEEDS_PER_LISTING, Overview, Range, Reservation, Store,
};
use crate::db;

const UNIQUE_VIOLATION_CODE: &str = "23505";
const EXCLUSION_VIOLATION_CODE: &str = "23P01";

#[derive(Clone)]
pub struct PostgresCalendarStore {
    pool: PgPool,
}

fn failed(context: &'static str) -> impl FnOnce(sqlx::Error) -> Error {
    move |error| Error::Database(context, error)
}

impl PostgresCalendarStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn user_tx(&self, user_id: Uuid) -> Result<db::Tx, Error> {
        db::user_tx(&self.pool, user_id)
            .await
            .map_err(failed("begin transaction"))
    }

    async fn host_tx(&self, host_id: Uuid, listing_id: Uuid) -> Result<db::Tx, Error> {
        let mut tx = self.user_tx(host_id).await?;
        let owned: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.listings WHERE id = $1 AND host_id = $2)",
        )
        .bind(listing_id)
        .bind(host_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("look up listing"))?;
        if !owned {
            return Err(Error::ListingNotFound);
        }
        Ok(tx)
    }
}

async fn commit(tx: db::Tx) -> Result<(), Error> {
    tx.commit().await.map_err(failed("commit transaction"))
}

fn read_feed(row: &PgRow) -> Result<Feed, sqlx::Error> {
    Ok(Feed {
        id: row.try_get(0)?,
        name: row.try_get(1)?,
        url: row.try_get(2)?,
        last_synced_at: row.try_get(3)?,
        last_error: row.try_get(4)?,
        blocked_nights: row.try_get(5)?,
    })
}

async fn read_blocks(
    connection: &mut PgConnection,
    query: &'static str,
    listing_id: Uuid,
    today: NaiveDate,
) -> Result<Vec<Block>, Error> {
    let rows = sqlx::query(query)
        .bind(listing_id)
        .bind(today)
        .fetch_all(connection)
        .await
        .map_err(failed("list blocked dates"))?;
    rows.iter()
        .map(|row| {
            Ok(Block {
                id: row.try_get(0)?,
                feed_name: row.try_get(1)?,
                starts_on: date_only(row.try_get(2)?),
                ends_on: date_only(row.try_get(3)?),
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(failed("read blocked dates"))
}

fn date_only(date: NaiveDate) -> String {
    date.format("%Y-%m-%d").to_string()
}

async fn insert_blocks(
    connection: &mut PgConnection,
    due: &DueFeed,
    blocks: &[Range],
) -> Result<(), Error> {
    if blocks.is_empty() {
        return Ok(());
    }
    let ids: Vec<Uuid> = blocks.iter().map(|_| Uuid::new_v4()).collect();
    let starts: Vec<NaiveDate> = blocks.iter().map(|block| block.starts_on).collect();
    let ends: Vec<NaiveDate> = blocks.iter().map(|block| block.ends_on).collect();
    sqlx::query(
        "
		INSERT INTO app.listing_calendar_blocks (id, feed_id, listing_id, host_id, starts_on, ends_on)
		SELECT block.id, $1, $2, $3, block.starts_on, block.ends_on
		FROM unnest($4::uuid[], $5::date[], $6::date[]) AS block (id, starts_on, ends_on)",
    )
    .bind(due.id)
    .bind(due.listing_id)
    .bind(due.host_id)
    .bind(ids)
    .bind(starts)
    .bind(ends)
    .execute(connection)
    .await
    .map_err(failed("block dates"))?;
    Ok(())
}

#[async_trait]
impl Store for PostgresCalendarStore {
    async fn overview(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        new_token: &str,
        today: NaiveDate,
    ) -> Result<Overview, Error> {
        let mut tx = self.host_tx(host_id, listing_id).await?;
        sqlx::query(
            "
			INSERT INTO app.listing_calendar_links (listing_id, host_id, token)
			VALUES ($1, $2, $3) ON CONFLICT (listing_id) DO NOTHING",
        )
        .bind(listing_id)
        .bind(host_id)
        .bind(new_token)
        .execute(&mut *tx)
        .await
        .map_err(failed("create calendar link"))?;
        let export_token: String = sqlx::query_scalar(
            "SELECT token FROM app.listing_calendar_links WHERE listing_id = $1",
        )
        .bind(listing_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("read calendar link"))?;
        let feeds = sqlx::query(
            "
		SELECT f.id, f.name, f.url, f.last_synced_at, coalesce(f.last_error, ''),
		       coalesce(sum(b.ends_on - greatest(b.starts_on, $2::date)) FILTER (WHERE b.ends_on > $2::date), 0)
		FROM app.listing_calendar_feeds f
		LEFT JOIN app.listing_calendar_blocks b ON b.feed_id = f.id
		WHERE f.listing_id = $1
		GROUP BY f.id
		ORDER BY f.created_at, f.id",
        )
        .bind(listing_id)
        .bind(today)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("list calendars"))?
        .iter()
        .map(read_feed)
        .collect::<Result<Vec<_>, _>>()
        .map_err(failed("read calendar"))?;
        let blocks = read_blocks(
            &mut tx,
            "
			SELECT CASE WHEN b.feed_id IS NULL AND b.channel_booking_id IS NULL THEN b.id::text ELSE '' END,
			       coalesce(f.name, nullif(c.channel, ''),
			                CASE WHEN b.channel_booking_id IS NULL THEN 'Blocked by you' ELSE 'Another site' END),
			       b.starts_on, b.ends_on
			FROM app.listing_calendar_blocks b
			LEFT JOIN app.listing_calendar_feeds f ON f.id = b.feed_id
			LEFT JOIN LATERAL (
			    SELECT r.channel FROM app.channel_booking_revisions r
			    WHERE r.listing_id = b.listing_id AND r.booking_id = b.channel_booking_id
			    ORDER BY r.revised_at DESC LIMIT 1
			) c ON true
			WHERE b.listing_id = $1 AND b.ends_on >= $2
			ORDER BY b.starts_on, f.name
			LIMIT 500",
            listing_id,
            today,
        )
        .await?;
        let conflicts = read_blocks(
            &mut tx,
            "
			SELECT '', coalesce(f.name, nullif(c.channel, ''), 'Another site'), b.starts_on, b.ends_on
			FROM app.listing_calendar_blocks b
			LEFT JOIN app.listing_calendar_feeds f ON f.id = b.feed_id
			LEFT JOIN LATERAL (
			    SELECT r.channel FROM app.channel_booking_revisions r
			    WHERE r.listing_id = b.listing_id AND r.booking_id = b.channel_booking_id
			    ORDER BY r.revised_at DESC LIMIT 1
			) c ON true
			WHERE b.listing_id = $1 AND b.ends_on >= $2
			  AND (b.feed_id IS NOT NULL OR b.channel_booking_id IS NOT NULL)
			  AND EXISTS (
			      SELECT 1 FROM app.bookings k
			      WHERE k.listing_id = b.listing_id
			        AND k.status IN ('requested', 'pending', 'confirmed')
			        AND daterange(k.starts_on, k.ends_on, '[)') && daterange(b.starts_on, b.ends_on, '[)')
			        AND (b.channel_booking_id IS NOT NULL OR (k.starts_on, k.ends_on) <> (b.starts_on, b.ends_on))
			  )
			ORDER BY b.starts_on, f.name
			LIMIT 100",
            listing_id,
            today,
        )
        .await?;
        commit(tx).await?;
        Ok(Overview {
            export_token,
            feeds,
            blocks,
            conflicts,
        })
    }

    async fn replace_token(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        token: &str,
    ) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id, listing_id).await?;
        sqlx::query(
            "UPDATE app.listing_calendar_links SET token = $2, created_at = now() WHERE listing_id = $1",
        )
        .bind(listing_id)
        .bind(token)
        .execute(&mut *tx)
        .await
        .map_err(failed("replace calendar link"))?;
        commit(tx).await
    }

    async fn add_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed: &Feed,
        blocks: &[Range],
        synced_at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id, listing_id).await?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('calendar-feeds:' || $1::uuid::text, 0))",
        )
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("lock calendars"))?;
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM app.listing_calendar_feeds WHERE listing_id = $1",
        )
        .bind(listing_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("count calendars"))?;
        if usize::try_from(held).is_ok_and(|held| held >= MAX_FEEDS_PER_LISTING) {
            return Err(Error::TooManyFeeds);
        }
        sqlx::query(
            "
			INSERT INTO app.listing_calendar_feeds (id, listing_id, host_id, name, url, last_attempt_at, last_synced_at)
			VALUES ($1, $2, $3, $4, $5, $6, $6)",
        )
        .bind(feed.id)
        .bind(listing_id)
        .bind(host_id)
        .bind(&feed.name)
        .bind(&feed.url)
        .bind(synced_at)
        .execute(&mut *tx)
        .await
        .map_err(|error| match db::error_code(&error).as_deref() {
            Some(UNIQUE_VIOLATION_CODE) => Error::DuplicateFeed,
            _ => Error::Database("add calendar", error),
        })?;
        let due = DueFeed {
            id: feed.id,
            listing_id,
            host_id,
            url: String::new(),
        };
        insert_blocks(&mut tx, &due, blocks).await?;
        commit(tx).await
    }

    async fn feed(&self, host_id: Uuid, listing_id: Uuid, feed_id: Uuid) -> Result<Feed, Error> {
        let mut tx = self.host_tx(host_id, listing_id).await?;
        let (name, url): (String, String) = sqlx::query_as(
            "SELECT name, url FROM app.listing_calendar_feeds WHERE id = $1 AND listing_id = $2",
        )
        .bind(feed_id)
        .bind(listing_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("read calendar"))?
        .ok_or(Error::FeedNotFound)?;
        commit(tx).await?;
        Ok(Feed {
            id: feed_id,
            name,
            url,
            ..Feed::default()
        })
    }

    async fn remove_feed(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        feed_id: Uuid,
    ) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id, listing_id).await?;
        let removed =
            sqlx::query("DELETE FROM app.listing_calendar_feeds WHERE id = $1 AND listing_id = $2")
                .bind(feed_id)
                .bind(listing_id)
                .execute(&mut *tx)
                .await
                .map_err(failed("remove calendar"))?;
        if removed.rows_affected() == 0 {
            return Err(Error::FeedNotFound);
        }
        commit(tx).await
    }

    async fn add_host_block(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        dates: Range,
    ) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id, listing_id).await?;
        sqlx::query(
            "
			INSERT INTO app.listing_calendar_blocks (id, listing_id, host_id, starts_on, ends_on)
			VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(Uuid::new_v4())
        .bind(listing_id)
        .bind(host_id)
        .bind(dates.starts_on)
        .bind(dates.ends_on)
        .execute(&mut *tx)
        .await
        .map_err(|error| match db::error_code(&error).as_deref() {
            Some(EXCLUSION_VIOLATION_CODE) => Error::DatesBooked,
            Some(UNIQUE_VIOLATION_CODE) => Error::AlreadyBlocked,
            _ => Error::Database("block dates", error),
        })?;
        commit(tx).await
    }

    async fn remove_host_block(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        block_id: Uuid,
    ) -> Result<(), Error> {
        let mut tx = self.host_tx(host_id, listing_id).await?;
        let removed = sqlx::query(
            "
			DELETE FROM app.listing_calendar_blocks
			WHERE id = $1 AND listing_id = $2 AND feed_id IS NULL AND channel_booking_id IS NULL",
        )
        .bind(block_id)
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("unblock dates"))?;
        if removed.rows_affected() == 0 {
            return Err(Error::BlockNotFound);
        }
        commit(tx).await
    }

    async fn replace_blocks(
        &self,
        due: &DueFeed,
        blocks: &[Range],
        synced_at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = self.user_tx(due.host_id).await?;
        let marked = sqlx::query(
            "
			UPDATE app.listing_calendar_feeds
			SET last_attempt_at = $2, last_synced_at = $2, last_error = NULL
			WHERE id = $1",
        )
        .bind(due.id)
        .bind(synced_at)
        .execute(&mut *tx)
        .await
        .map_err(failed("mark calendar synced"))?;
        if marked.rows_affected() > 0 {
            sqlx::query("DELETE FROM app.listing_calendar_blocks WHERE feed_id = $1")
                .bind(due.id)
                .execute(&mut *tx)
                .await
                .map_err(failed("clear blocked dates"))?;
            insert_blocks(&mut tx, due, blocks).await?;
        }
        commit(tx).await
    }

    async fn record_failure(
        &self,
        due: &DueFeed,
        reason: &str,
        attempted_at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = self.user_tx(due.host_id).await?;
        sqlx::query(
            "UPDATE app.listing_calendar_feeds SET last_attempt_at = $2, last_error = $3 WHERE id = $1",
        )
        .bind(due.id)
        .bind(attempted_at)
        .bind(reason)
        .execute(&mut *tx)
        .await
        .map_err(failed("record calendar failure"))?;
        commit(tx).await
    }

    async fn claim_due(
        &self,
        not_attempted_since: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<DueFeed>, Error> {
        let rows = sqlx::query(
            "SELECT id, listing_id, host_id, url FROM app.claim_due_calendar_feeds($1, $2)",
        )
        .bind(not_attempted_since)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(failed("claim due calendars"))?;
        rows.iter()
            .map(|row| {
                Ok(DueFeed {
                    id: row.try_get(0)?,
                    listing_id: row.try_get(1)?,
                    host_id: row.try_get(2)?,
                    url: row.try_get(3)?,
                })
            })
            .collect::<Result<_, sqlx::Error>>()
            .map_err(failed("claim due calendars"))
    }

    async fn export(
        &self,
        token: &str,
        earliest_checkout: NaiveDate,
    ) -> Result<Vec<Reservation>, Error> {
        let export_failed = |error| Error::Database("export calendar", error);
        let mut tx = db::public_tx(&self.pool).await.map_err(export_failed)?;
        let rows = sqlx::query(
            "SELECT booking_id, starts_on, ends_on, created_at FROM app.calendar_export($1, $2)",
        )
        .bind(token)
        .bind(earliest_checkout)
        .fetch_all(&mut *tx)
        .await
        .map_err(export_failed)?;
        let mut reservations = Vec::new();
        for row in &rows {
            if let Some(id) = row.try_get::<Option<Uuid>, _>(0).map_err(export_failed)? {
                reservations.push(Reservation {
                    id,
                    starts_on: row.try_get(1).map_err(export_failed)?,
                    ends_on: row.try_get(2).map_err(export_failed)?,
                    created_at: row.try_get(3).map_err(export_failed)?,
                });
            }
        }
        tx.commit().await.map_err(export_failed)?;
        if rows.is_empty() {
            return Err(Error::CalendarUnknown);
        }
        Ok(reservations)
    }
}

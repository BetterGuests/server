use async_trait::async_trait;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{Error, Event, Kind, Query, Store};
use crate::db;

const EVENTS_SQL: &str = r#"
WITH feed AS (
	(SELECT 'booking_requested' AS kind, COALESCE(b.requested_at, b.created_at) AS at, b.id AS ref_id, l.id AS listing_id,
	        l.title, l.city, l.latitude, l.longitude, 0 AS amount_cents, '' AS currency,
	        b.guest_id, l.host_id, b.status AS detail
	 FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
	 WHERE b.shown_to_host AND COALESCE(b.requested_at, b.created_at) > $1
	 ORDER BY COALESCE(b.requested_at, b.created_at) DESC LIMIT $3)
	UNION ALL
	(SELECT 'booking_cancelled', c.created_at, c.booking_id, l.id,
	        l.title, l.city, l.latitude, l.longitude, 0, '',
	        c.guest_id, c.host_id, c.cancelled_by
	 FROM app.booking_cancellations c JOIN app.listings l ON l.id = c.listing_id
	 WHERE c.created_at > $1 ORDER BY c.created_at DESC LIMIT $3)
	UNION ALL
	(SELECT 'stay_reported', r.created_at, r.booking_id, l.id,
	        l.title, l.city, l.latitude, l.longitude, 0, '',
	        r.guest_id, r.host_id, r.status
	 FROM app.stay_reports r
	 JOIN app.bookings b ON b.id = r.booking_id
	 JOIN app.listings l ON l.id = b.listing_id
	 WHERE r.created_at > $1 ORDER BY r.created_at DESC LIMIT $3)
	UNION ALL
	(SELECT 'review_posted', v.created_at, v.id, l.id,
	        l.title, l.city, l.latitude, l.longitude, 0, '',
	        v.guest_id, l.host_id, v.rating::text
	 FROM app.listing_reviews v JOIN app.listings l ON l.id = v.listing_id
	 WHERE v.created_at > $1 ORDER BY v.created_at DESC LIMIT $3)
	UNION ALL
	(SELECT 'listing_published', l.published_at, l.id, l.id,
	        l.title, l.city, l.latitude, l.longitude, 0, '',
	        NULL::uuid, l.host_id, ''
	 FROM app.listings l
	 WHERE l.published_at > $1 ORDER BY l.published_at DESC LIMIT $3)
	UNION ALL
	(SELECT 'listing_paused', s.created_at, s.listing_id, l.id,
	        l.title, l.city, l.latitude, l.longitude, 0, '',
	        NULL::uuid, s.host_id, s.reason
	 FROM app.listing_suspensions s JOIN app.listings l ON l.id = s.listing_id
	 WHERE s.created_at > $1 ORDER BY s.created_at DESC LIMIT $3)
	UNION ALL
	(SELECT 'document_sent', d.created_at, d.id, l.id,
	        l.title, l.city, l.latitude, l.longitude, 0, '',
	        NULL::uuid, d.host_id, d.document_type
	 FROM app.property_proofs d JOIN app.listings l ON l.id = d.listing_id
	 WHERE d.created_at > $1 ORDER BY d.created_at DESC LIMIT $3)
)
SELECT kind, at, ref_id, listing_id, title, city, latitude, longitude, amount_cents, currency,
       guest_id, host_id, detail
FROM feed
WHERE kind = ANY($2)
ORDER BY at DESC, ref_id
LIMIT $3"#;

pub struct PostgresTeamEventsStore {
    pool: PgPool,
}

impl PostgresTeamEventsStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn context(message: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Database(message, error)
}

fn event(row: &PgRow) -> Result<Event, sqlx::Error> {
    let kind: String = row.try_get(0)?;
    Ok(Event {
        kind: Kind::parse(&kind)
            .ok_or_else(|| sqlx::Error::Decode(format!("unknown event kind {kind}").into()))?,
        at: row.try_get(1)?,
        ref_id: row.try_get(2)?,
        listing_id: row.try_get(3)?,
        listing_title: row.try_get(4)?,
        city: row.try_get(5)?,
        latitude: row.try_get(6)?,
        longitude: row.try_get(7)?,
        amount_cents: row.try_get(8)?,
        currency: row.try_get(9)?,
        guest_account_id: row.try_get(10)?,
        host_account_id: row.try_get(11)?,
        detail: row.try_get(12)?,
    })
}

#[async_trait]
impl Store for PostgresTeamEventsStore {
    async fn events(&self, admin_id: Uuid, query: &Query) -> Result<Vec<Event>, Error> {
        let kinds: Vec<&str> = query.kinds.iter().map(|kind| kind.as_str()).collect();
        let mut tx = db::user_tx(&self.pool, admin_id)
            .await
            .map_err(context("begin"))?;
        let rows = sqlx::query(EVENTS_SQL)
            .bind(query.since)
            .bind(kinds)
            .bind(query.limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(context("query team events"))?;
        let events = rows
            .iter()
            .map(event)
            .collect::<Result<Vec<_>, _>>()
            .map_err(context("scan team event"))?;
        tx.commit().await.map_err(context("commit"))?;
        Ok(events)
    }
}

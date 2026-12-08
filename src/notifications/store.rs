use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::{
    Alert, BookingDetails, BookingReader, Digest, EmailPreferences, EmailQueue, Error, Inbox,
    InboxStore, Journey, JourneyStore, Kind, MAX_INTERESTS, Notification, PendingEmail, Pick,
    PicksQueue, Posted, PreferenceStore, Role, TeamAlert, TeamAlertQueue, ThreadNote, Unsubscriber,
};
use crate::db;

pub struct PostgresNotificationStore {
    pool: PgPool,
}

impl PostgresNotificationStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn member_emails(
        &self,
        limit: i32,
        include_categorized: bool,
    ) -> Result<Vec<PendingEmail>, Error> {
        sqlx::query(
            "SELECT email_id, account_id, COALESCE(booking_id, '00000000-0000-0000-0000-000000000000'::uuid),
		        COALESCE(conversation_id, '00000000-0000-0000-0000-000000000000'::uuid), kind, title, body, category,
		        COALESCE(unsubscribe_token, '00000000-0000-0000-0000-000000000000'::uuid), as_host
		 FROM app.member_emails_awaiting($1, $2)",
        )
        .bind(limit)
        .bind(include_categorized)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| Error::Database("query waiting member email", error))?
        .iter()
        .map(member_email)
        .collect::<Result<_, _>>()
        .map_err(|error| Error::Database("read waiting member email", error))
    }

    async fn with_native_identity_alerts(
        &self,
        mut alerts: Vec<TeamAlert>,
    ) -> Result<Vec<TeamAlert>, Error> {
        let failed = |error| Error::Database("queue native identity alerts", error);
        let rows = sqlx::query(
            "SELECT account_id, COALESCE(booking_id, '00000000-0000-0000-0000-000000000000'::uuid), kind, title, body, for_team
		 FROM app.queue_native_identity_alerts()",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(failed)?;
        for row in &rows {
            alerts.push(team_alert(row).map_err(failed)?);
        }
        Ok(alerts)
    }
}

fn kind(row: &PgRow, index: usize) -> Result<Kind, sqlx::Error> {
    Ok(Kind::from(row.try_get::<String, _>(index)?))
}

fn role(name: &str) -> Role {
    match name {
        "team" => Role::Team,
        "guest" => Role::Guest,
        _ => Role::Host,
    }
}

fn notification(row: &PgRow) -> Result<Notification, sqlx::Error> {
    Ok(Notification {
        id: row.try_get(0)?,
        booking_id: row.try_get(1)?,
        role: role(row.try_get(2)?),
        kind: kind(row, 3)?,
        title: row.try_get(4)?,
        body: row.try_get(5)?,
        created_at: row.try_get(6)?,
        read_at: row.try_get(7)?,
    })
}

fn journey(row: &PgRow) -> Result<Journey, sqlx::Error> {
    Ok(Journey {
        booking_id: row.try_get(0)?,
        listing_title: row.try_get(1)?,
        status: row.try_get(2)?,
        guest_id: row.try_get(3)?,
        host_id: row.try_get(4)?,
        guest_name: row.try_get(5)?,
        starts_on: row.try_get(6)?,
        ends_on: row.try_get(7)?,
        check_in_time: row.try_get(8)?,
        check_out_time: row.try_get(9)?,
        time_zone: row.try_get(10)?,
        completed_at: row.try_get(11)?,
        checked_in_at: row.try_get(12)?,
        checked_out_at: row.try_get(13)?,
        has_arrival_guide: row.try_get(14)?,
        guest_reviewed: row.try_get(15)?,
        host_reviewed: row.try_get(16)?,
        guest_review_published: row.try_get(17)?,
        host_review_published: row.try_get(18)?,
        sent_notifications: row.try_get(19)?,
        posted_events: row.try_get(20)?,
        cancelled_by: row.try_get(21)?,
        report_status: row.try_get(22)?,
        approved_at: row.try_get(23)?,
    })
}

fn team_alert(row: &PgRow) -> Result<TeamAlert, sqlx::Error> {
    Ok(TeamAlert {
        recipient: row.try_get(0)?,
        booking_id: row.try_get(1)?,
        kind: kind(row, 2)?,
        title: row.try_get(3)?,
        body: row.try_get(4)?,
        for_team: row.try_get(5)?,
    })
}

fn safety_email(row: &PgRow) -> Result<PendingEmail, sqlx::Error> {
    Ok(PendingEmail {
        notification_id: row.try_get(0)?,
        account_id: row.try_get(1)?,
        booking_id: row.try_get(2)?,
        kind: kind(row, 3)?,
        title: row.try_get(4)?,
        body: row.try_get(5)?,
        for_team: row.try_get(6)?,
        team_email: row.try_get(7)?,
        ..PendingEmail::default()
    })
}

fn member_email(row: &PgRow) -> Result<PendingEmail, sqlx::Error> {
    Ok(PendingEmail {
        notification_id: row.try_get(0)?,
        account_id: row.try_get(1)?,
        booking_id: row.try_get(2)?,
        conversation_id: row.try_get(3)?,
        kind: kind(row, 4)?,
        title: row.try_get(5)?,
        body: row.try_get(6)?,
        category: row.try_get(7)?,
        unsubscribe: row.try_get(8)?,
        as_host: row.try_get(9)?,
        ..PendingEmail::default()
    })
}

fn booking_details(row: &PgRow) -> Result<BookingDetails, sqlx::Error> {
    Ok(BookingDetails {
        listing_id: row.try_get(0)?,
        listing_title: row.try_get(1)?,
        city: row.try_get(2)?,
        region: row.try_get(3)?,
        address_line1: row.try_get(4)?,
        address_line2: row.try_get(5)?,
        postal_code: row.try_get(6)?,
        starts_on: row.try_get(7)?,
        ends_on: row.try_get(8)?,
        check_in_time: row.try_get(9)?,
        check_out_time: row.try_get(10)?,
        guest_name: row.try_get(11)?,
        host_name: row.try_get(12)?,
        is_host: row.try_get(13)?,
        status: row.try_get(14)?,
        nightly_cents: row.try_get(15)?,
        conversation_id: row.try_get(16)?,
        has_photo: row.try_get(17)?,
    })
}

#[async_trait]
impl InboxStore for PostgresNotificationStore {
    async fn list(&self, actor_id: Uuid, limit: i64) -> Result<Inbox, Error> {
        let failed = |error| Error::Database("list notifications", error);
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(failed)?;
        let unread_count: i32 = sqlx::query_scalar(
            "SELECT count(*)::integer FROM app.notifications WHERE account_id = $1 AND read_at IS NULL",
        )
        .bind(actor_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|error| Error::Database("list notifications: count unread", error))?;
        let rows = sqlx::query(
            "SELECT n.id, COALESCE(n.booking_id, '00000000-0000-0000-0000-000000000000'::uuid),
			        CASE WHEN n.for_team THEN 'team' WHEN b.guest_id = n.account_id THEN 'guest' ELSE 'host' END,
			        n.kind, n.title, n.body, n.created_at, n.read_at
			 FROM app.notifications n
			 LEFT JOIN app.bookings b ON b.id = n.booking_id
			 WHERE n.account_id = $1
			 ORDER BY n.created_at DESC, n.id DESC
			 LIMIT $2",
        )
        .bind(actor_id)
        .bind(limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed)?;
        let notifications = rows
            .iter()
            .map(notification)
            .collect::<Result<_, _>>()
            .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(Inbox {
            notifications,
            unread_count: i64::from(unread_count),
        })
    }

    async fn mark_read(
        &self,
        actor_id: Uuid,
        notification_id: Uuid,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let failed = |error| Error::Database("mark notification read", error);
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(failed)?;
        let marked = sqlx::query(
            "UPDATE app.notifications SET read_at = COALESCE(read_at, $3) WHERE id = $1 AND account_id = $2",
        )
        .bind(notification_id)
        .bind(actor_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        if marked.rows_affected() == 0 {
            return Err(Error::NotificationNotFound);
        }
        tx.commit().await.map_err(failed)
    }

    async fn mark_all_read(&self, actor_id: Uuid, at: DateTime<Utc>) -> Result<(), Error> {
        let failed = |error| Error::Database("mark notifications read", error);
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(failed)?;
        sqlx::query(
            "UPDATE app.notifications SET read_at = $2 WHERE account_id = $1 AND read_at IS NULL",
        )
        .bind(actor_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)
    }
}

#[async_trait]
impl JourneyStore for PostgresNotificationStore {
    async fn journeys(&self, after: Uuid, limit: i32) -> Result<Vec<Journey>, Error> {
        sqlx::query(
            "SELECT booking_id, listing_title, status, guest_id, host_id, guest_name,
		        starts_on, ends_on, check_in_time, check_out_time, time_zone,
		        completed_at, checked_in_at, checked_out_at, has_arrival_guide,
		        guest_reviewed, host_reviewed, guest_review_published, host_review_published,
		        sent_notifications, posted_events,
		        cancelled_by, report_status,
		        app.booking_approved_at(booking_id)
		 FROM app.stay_journey($1, $2)",
        )
        .bind(after)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| Error::Database("query journeys", error))?
        .iter()
        .map(journey)
        .collect::<Result<_, _>>()
        .map_err(|error| Error::Database("scan journey", error))
    }

    async fn deliver_alert(
        &self,
        booking_id: Uuid,
        notification_id: Uuid,
        alert: &Alert,
    ) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT app.deliver_stay_notification($1, $2, $3, $4, $5, $6)")
            .bind(booking_id)
            .bind(alert.kind.as_str())
            .bind(alert.recipient)
            .bind(notification_id)
            .bind(&alert.title)
            .bind(&alert.body)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| Error::Database("deliver notification", error))
    }

    async fn post_note(
        &self,
        booking_id: Uuid,
        message_id: Uuid,
        conversation_id: Uuid,
        note: &ThreadNote,
    ) -> Result<Option<Posted>, Error> {
        let failed = |error| Error::Database("post stay message", error);
        let row = sqlx::query(
            "SELECT conversation_id, guest_id, host_id, created_at
		 FROM app.post_stay_message($1, $2, $3, $4, $5)",
        )
        .bind(booking_id)
        .bind(note.kind.as_str())
        .bind(message_id)
        .bind(conversation_id)
        .bind(&note.body)
        .fetch_optional(&self.pool)
        .await
        .map_err(failed)?;
        row.map(|row| {
            Ok(Posted {
                conversation_id: row.try_get(0)?,
                guest_id: row.try_get(1)?,
                host_id: row.try_get(2)?,
                created_at: row.try_get(3)?,
            })
        })
        .transpose()
        .map_err(failed)
    }
}

#[async_trait]
impl TeamAlertQueue for PostgresNotificationStore {
    async fn queue_team_alerts(&self) -> Result<Vec<TeamAlert>, Error> {
        let failed = |error| Error::Database("queue team alerts", error);
        let alerts = sqlx::query(
            "SELECT account_id, COALESCE(booking_id, '00000000-0000-0000-0000-000000000000'::uuid), kind, title, body, for_team
		 FROM (
		     SELECT account_id, booking_id, kind, title, body, for_team FROM app.queue_team_alerts()
		     UNION ALL
		     SELECT account_id, booking_id, kind, title, body, for_team FROM app.queue_user_report_alerts()
		     UNION ALL
		     SELECT account_id, booking_id, kind, title, body, for_team FROM app.queue_rejected_photo_alerts()
		 ) alerts",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(failed)?
        .iter()
        .map(team_alert)
        .collect::<Result<_, _>>()
        .map_err(failed)?;
        self.with_native_identity_alerts(alerts).await
    }
}

#[async_trait]
impl EmailQueue for PostgresNotificationStore {
    async fn awaiting_email(
        &self,
        limit: i32,
        include_categorized: bool,
    ) -> Result<Vec<PendingEmail>, Error> {
        let mut waiting: Vec<PendingEmail> = sqlx::query(
            "SELECT notification_id, account_id, COALESCE(booking_id, '00000000-0000-0000-0000-000000000000'::uuid),
		        kind, title, body, for_team, COALESCE(team_email, '')
		 FROM app.notifications_awaiting_email($1)",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| Error::Database("query waiting email", error))?
        .iter()
        .map(safety_email)
        .collect::<Result<_, _>>()
        .map_err(|error| Error::Database("read waiting email", error))?;
        waiting.extend(self.member_emails(limit, include_categorized).await?);
        Ok(waiting)
    }

    async fn record_email_attempt(
        &self,
        notification_id: Uuid,
        delivered: bool,
    ) -> Result<(), Error> {
        sqlx::query("SELECT app.record_member_email_attempt($1, $2)")
            .bind(notification_id)
            .bind(delivered)
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("record email attempt", error))?;
        Ok(())
    }
}

#[async_trait]
impl BookingReader for PostgresNotificationStore {
    async fn email_booking(
        &self,
        booking_id: Uuid,
        account_id: Uuid,
    ) -> Result<Option<BookingDetails>, Error> {
        let failed = |error| Error::Database("read booking for email", error);
        sqlx::query(
            "SELECT listing_id, listing_title, city, region, address_line1, address_line2, postal_code,
		        starts_on, ends_on, check_in_time, check_out_time, guest_name, host_name, is_host, status,
		        nightly_price_cents,
		        COALESCE(conversation_id, '00000000-0000-0000-0000-000000000000'::uuid), has_photo
		 FROM app.email_booking($1, $2)",
        )
        .bind(booking_id)
        .bind(account_id)
        .fetch_optional(&self.pool)
        .await
        .map_err(failed)?
        .as_ref()
        .map(booking_details)
        .transpose()
        .map_err(failed)
    }
}

#[async_trait]
impl PicksQueue for PostgresNotificationStore {
    async fn picks_due(&self, limit: i32) -> Result<Vec<Digest>, Error> {
        let rows = sqlx::query(
            "SELECT account_id, unsubscribe_token, listing_id, listing_title, city, region,
		        nightly_price_cents, currency, has_photo
		 FROM app.picks_due($1)",
        )
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(|error| Error::Database("query waiting picks", error))?;
        grouped_picks(&rows).map_err(|error| Error::Database("read waiting picks", error))
    }

    async fn record_picks_attempt(&self, account_id: Uuid, delivered: bool) -> Result<(), Error> {
        sqlx::query("SELECT app.record_picks_attempt($1, $2)")
            .bind(account_id)
            .bind(delivered)
            .execute(&self.pool)
            .await
            .map_err(|error| Error::Database("record picks attempt", error))?;
        Ok(())
    }
}

fn grouped_picks(rows: &[PgRow]) -> Result<Vec<Digest>, sqlx::Error> {
    let mut digests: Vec<Digest> = Vec::new();
    for row in rows {
        let account_id: Uuid = row.try_get(0)?;
        let unsubscribe: Uuid = row.try_get(1)?;
        let pick = Pick {
            listing_id: row.try_get(2)?,
            title: row.try_get(3)?,
            city: row.try_get(4)?,
            region: row.try_get(5)?,
            nightly_cents: row.try_get(6)?,
            currency: row.try_get(7)?,
            has_photo: row.try_get(8)?,
        };
        match digests.last_mut() {
            Some(digest) if digest.account_id == account_id => digest.picks.push(pick),
            _ => digests.push(Digest {
                account_id,
                unsubscribe,
                picks: vec![pick],
            }),
        }
    }
    Ok(digests)
}

#[async_trait]
impl PreferenceStore for PostgresNotificationStore {
    async fn preferences(&self, actor_id: Uuid) -> Result<EmailPreferences, Error> {
        let failed = |error| Error::Database("read email preferences", error);
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(failed)?;
        let picks: Option<bool> =
            sqlx::query_scalar("SELECT marketing FROM app.email_preferences WHERE account_id = $1")
                .bind(actor_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(EmailPreferences {
            picks: picks.unwrap_or_default(),
        })
    }

    async fn save_preferences(
        &self,
        actor_id: Uuid,
        preferences: EmailPreferences,
    ) -> Result<(), Error> {
        let failed = |error| Error::Database("save email preferences", error);
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(failed)?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(actor_id)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
        sqlx::query(
            "INSERT INTO app.email_preferences (account_id, marketing, marketing_opted_in_at)
			 VALUES ($1, $2, CASE WHEN $2 THEN now() END)
			 ON CONFLICT (account_id) DO UPDATE
			 SET marketing = EXCLUDED.marketing,
			     marketing_opted_in_at = COALESCE(EXCLUDED.marketing_opted_in_at, app.email_preferences.marketing_opted_in_at),
			     updated_at = now()",
        )
        .bind(actor_id)
        .bind(preferences.picks)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        if !preferences.picks {
            sqlx::query("DELETE FROM app.member_interests WHERE account_id = $1")
                .bind(actor_id)
                .execute(&mut *tx)
                .await
                .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }

    async fn save_interest(&self, actor_id: Uuid, kind: &str, subject: &str) -> Result<(), Error> {
        let failed = |error| Error::Database("save interest", error);
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(failed)?;
        let saved = sqlx::query(
            "INSERT INTO app.member_interests (account_id, kind, subject)
			 SELECT p.account_id, $2, $3 FROM app.email_preferences p
			 WHERE p.account_id = $1 AND p.marketing
			 ON CONFLICT (account_id, kind, subject) DO UPDATE SET seen_at = now()",
        )
        .bind(actor_id)
        .bind(kind)
        .bind(subject)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        if saved.rows_affected() > 0 {
            sqlx::query(
                "DELETE FROM app.member_interests
			 WHERE account_id = $1 AND id NOT IN (
			     SELECT id FROM app.member_interests WHERE account_id = $1 ORDER BY seen_at DESC LIMIT $2
			 )",
            )
            .bind(actor_id)
            .bind(MAX_INTERESTS)
            .execute(&mut *tx)
            .await
            .map_err(failed)?;
        }
        tx.commit().await.map_err(failed)
    }
}

#[async_trait]
impl Unsubscriber for PostgresNotificationStore {
    async fn unsubscribe(&self, token: Uuid, category: &str) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT app.unsubscribe_email($1, $2)")
            .bind(token)
            .bind(category)
            .fetch_one(&self.pool)
            .await
            .map_err(|error| Error::Database("unsubscribe email", error))
    }
}

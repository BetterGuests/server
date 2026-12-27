use std::sync::LazyLock;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::service::draft_preview;
use super::{
    Draft, Error, MAX_LISTED_THREADS, Message, OpenTarget, PREVIEW_RUNES, Participants, Reaction,
    Reply, Role, Stay, Store, Summary,
};
use crate::db;
use crate::guest_mail;
use crate::stays::STARTED_STAY_CONDITION;

macro_rules! booking_still_open {
    () => {
        "(b.status IN ('requested', 'pending') OR (b.status = 'confirmed' AND b.ends_on >= current_date))"
    };
}

macro_rules! stay_still_open {
    () => {
        concat!(
            "b.listing_id = c.listing_id AND b.guest_id = c.guest_id AND ",
            booking_still_open!()
        )
    };
}

macro_rules! hidden_at_for {
    () => {
        "CASE WHEN c.host_id = $1 THEN c.host_hidden_at ELSE c.guest_hidden_at END"
    };
}

macro_rules! pinned_at_for {
    () => {
        "CASE WHEN c.host_id = $1 THEN c.host_pinned_at ELSE c.guest_pinned_at END"
    };
}

macro_rules! summary_from {
    () => {
        concat!(
            "FROM app.conversations c
	LEFT JOIN app.listings l ON l.id = c.listing_id
	LEFT JOIN app.account_names gn ON gn.account_id = c.guest_id
	LEFT JOIN app.account_names hn ON hn.account_id = c.host_id
	LEFT JOIN LATERAL (
		SELECT b.id, b.starts_on, b.ends_on, b.status::text AS status
		FROM app.bookings b
		WHERE b.listing_id = c.listing_id AND b.guest_id = c.guest_id AND b.shown_to_host
		ORDER BY ",
            booking_still_open!(),
            " DESC,
		         CASE WHEN ",
            booking_still_open!(),
            " THEN b.starts_on END ASC,
		         b.status IN ('confirmed', 'completed') DESC,
		         b.starts_on DESC, b.id
		LIMIT 1
	) stay ON true"
        )
    };
}

macro_rules! message_columns {
    () => {
        "m.id, m.conversation_id, COALESCE(m.sender_id, '00000000-0000-0000-0000-000000000000'::uuid),
	CASE WHEN m.sender_id IS NULL THEN 'system' WHEN m.sender_id = c.host_id THEN 'host' ELSE 'guest' END,
	m.body, m.created_at, m.booking_id,
	r.id,
	CASE WHEN r.id IS NULL THEN NULL WHEN r.sender_id IS NULL THEN 'system' WHEN r.sender_id = c.host_id THEN 'host' ELSE 'guest' END,
	CASE WHEN r.body = '' THEN CASE WHEN r.sticker IS NULL THEN 'Photo' ELSE 'Sticker' END ELSE left(r.body, 200) END,
	ARRAY(SELECT x.emoji FROM app.message_reactions x WHERE x.message_id = m.id ORDER BY x.created_at, x.id),
	ARRAY(SELECT CASE WHEN x.account_id = c.host_id THEN 'host' ELSE 'guest' END
	      FROM app.message_reactions x WHERE x.message_id = m.id ORDER BY x.created_at, x.id),
	m.automatic, m.private, COALESCE(m.image_key, ''), COALESCE(m.sticker, '')"
    };
}

macro_rules! message_from {
    () => {
        "FROM app.messages m
	JOIN app.conversations c ON c.id = m.conversation_id
	LEFT JOIN app.messages r ON r.id = m.reply_to_id"
    };
}

static SUMMARY_COLUMNS: LazyLock<String> = LazyLock::new(|| {
    [
        "c.id, c.listing_id, COALESCE(l.title, ''), c.guest_id, c.host_id,
	CASE WHEN c.host_id = $1 THEN 'host' ELSE 'guest' END,
	CASE WHEN c.host_id = $1 THEN COALESCE(gn.display_name, 'Guest') ELSE COALESCE(l.host_name, 'Host') END,
	CASE WHEN c.host_id = $1 THEN COALESCE(gn.avatar_url, '') ELSE COALESCE(l.host_avatar_url, hn.avatar_url, '') END,
	c.last_message_at, COALESCE(c.last_message_preview, ''),
	(SELECT count(*) FROM app.messages m
	 WHERE m.conversation_id = c.id AND m.sender_id <> $1
	   AND m.created_at > COALESCE(CASE WHEN c.host_id = $1 THEN c.host_read_at ELSE c.guest_read_at END, 'epoch'::timestamptz)),
	NOT EXISTS (SELECT 1 FROM app.bookings b WHERE ",
        stay_still_open!(),
        "),
	",
        pinned_at_for!(),
        " IS NOT NULL,
	EXISTS (SELECT 1 FROM app.bookings b
	        WHERE b.listing_id = c.listing_id AND b.guest_id = c.guest_id AND b.shown_to_host)
	  AND NOT EXISTS (SELECT 1 FROM app.bookings b WHERE ",
        stay_still_open!(),
        "),
	c.host_id = $1 AND EXISTS (SELECT 1 FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
	  WHERE l.host_id = c.host_id AND b.guest_id = c.guest_id AND ",
        STARTED_STAY_CONDITION,
        "now()),
	stay.id, to_char(stay.starts_on, 'YYYY-MM-DD'), to_char(stay.ends_on, 'YYYY-MM-DD'), stay.status,
	c.guest_id = $1 AND app.booking_email_changed(c.id)",
    ]
    .concat()
});

static GET_SUMMARY: LazyLock<String> = LazyLock::new(|| {
    [
        "SELECT ",
        SUMMARY_COLUMNS.as_str(),
        " ",
        summary_from!(),
        " WHERE c.id = $2 AND (c.guest_id = $1 OR c.host_id = $1)",
    ]
    .concat()
});

static LIST_SUMMARIES: LazyLock<String> = LazyLock::new(|| {
    [
        "SELECT ",
        SUMMARY_COLUMNS.as_str(),
        " ",
        summary_from!(),
        "
			 WHERE (c.guest_id = $1 OR c.host_id = $1)
			   AND (",
        hidden_at_for!(),
        " IS NULL OR COALESCE(c.last_message_at, c.created_at) > ",
        hidden_at_for!(),
        ")
			 ORDER BY ",
        pinned_at_for!(),
        " DESC NULLS LAST, COALESCE(c.last_message_at, c.created_at) DESC
			 LIMIT $2",
    ]
    .concat()
});

const LIST_MESSAGES: &str = concat!(
    "SELECT ",
    message_columns!(),
    " ",
    message_from!(),
    "
			 WHERE m.conversation_id = $2 AND ($3::timestamptz IS NULL OR m.created_at < $3)
			   AND m.created_at > COALESCE(",
    hidden_at_for!(),
    ", '-infinity'::timestamptz)
			 ORDER BY m.created_at DESC, m.id DESC
			 LIMIT $4"
);

const SELECT_MESSAGE: &str = concat!(
    "SELECT ",
    message_columns!(),
    " ",
    message_from!(),
    " WHERE m.id = $1 AND m.conversation_id = $2"
);

const STAY_IS_OPEN: &str = concat!(
    "SELECT EXISTS (SELECT 1 FROM app.conversations c JOIN app.bookings b ON ",
    stay_still_open!(),
    " WHERE c.id = $1)"
);

const ENSURE_ACCOUNT: &str =
    "INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING";

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |source| Error::Database { context, source }
}

fn parse_role(value: &str) -> Role {
    match value {
        "host" => Role::Host,
        "system" => Role::System,
        _ => Role::Guest,
    }
}

#[derive(Clone)]
pub struct PostgresMessageStore {
    pool: PgPool,
}

impl PostgresMessageStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

pub async fn resolve_target(
    connection: &mut PgConnection,
    actor_id: Uuid,
    target: OpenTarget,
) -> Result<(Participants, Uuid), Error> {
    let resolve = failed("resolve conversation target");
    let found = if target.booking_id.is_nil() {
        let host: Option<Uuid> = sqlx::query_scalar(
            "SELECT host_id FROM app.listings
			 WHERE id = $1 AND status = 'published' AND NOT app.listing_taken_down(id)",
        )
        .bind(target.listing_id)
        .fetch_optional(connection)
        .await
        .map_err(resolve)?;
        host.map(|host_id| {
            let participants = Participants {
                guest_id: actor_id,
                host_id,
            };
            (participants, target.listing_id)
        })
    } else {
        let booking: Option<(Uuid, Uuid, Uuid)> = sqlx::query_as(
            "SELECT b.listing_id, b.guest_id, l.host_id
			 FROM app.bookings b JOIN app.listings l ON l.id = b.listing_id
			 WHERE b.id = $1 AND (b.guest_id = $2 OR l.host_id = $2)",
        )
        .bind(target.booking_id)
        .bind(actor_id)
        .fetch_optional(connection)
        .await
        .map_err(resolve)?;
        booking
            .map(|(listing_id, guest_id, host_id)| (Participants { guest_id, host_id }, listing_id))
    };
    let (participants, listing_id) = found.ok_or(Error::ConversationNotFound)?;
    if participants.guest_id == participants.host_id {
        return Err(Error::InvalidConversation(
            "you cannot message yourself".to_owned(),
        ));
    }
    Ok((participants, listing_id))
}

pub async fn lock_participants(
    connection: &mut PgConnection,
    actor_id: Uuid,
    conversation_id: Uuid,
) -> Result<Participants, Error> {
    let found: Option<(Uuid, Uuid)> = sqlx::query_as(
        "SELECT guest_id, host_id FROM app.conversations
		 WHERE id = $1 AND (guest_id = $2 OR host_id = $2)
		 FOR UPDATE",
    )
    .bind(conversation_id)
    .bind(actor_id)
    .fetch_optional(connection)
    .await
    .map_err(failed("select conversation"))?;
    let (guest_id, host_id) = found.ok_or(Error::ConversationNotFound)?;
    Ok(Participants { guest_id, host_id })
}

pub async fn require_message_in(
    connection: &mut PgConnection,
    conversation_id: Uuid,
    message_id: Uuid,
) -> Result<(), Error> {
    let exists: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM app.messages WHERE id = $1 AND conversation_id = $2)",
    )
    .bind(message_id)
    .bind(conversation_id)
    .fetch_one(connection)
    .await
    .map_err(failed("check message"))?;
    if !exists {
        return Err(Error::MessageNotFound);
    }
    Ok(())
}

pub async fn require_participant(
    connection: &mut PgConnection,
    actor_id: Uuid,
    conversation_id: Uuid,
) -> Result<(), Error> {
    let participant: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM app.conversations WHERE id = $1 AND (guest_id = $2 OR host_id = $2))",
    )
    .bind(conversation_id)
    .bind(actor_id)
    .fetch_one(connection)
    .await
    .map_err(failed("check participant"))?;
    if !participant {
        return Err(Error::ConversationNotFound);
    }
    Ok(())
}

pub async fn select_message(
    connection: &mut PgConnection,
    conversation_id: Uuid,
    message_id: Uuid,
) -> Result<Message, Error> {
    let row = sqlx::query(SELECT_MESSAGE)
        .bind(message_id)
        .bind(conversation_id)
        .fetch_optional(connection)
        .await
        .map_err(failed("select message"))?
        .ok_or(Error::MessageNotFound)?;
    scan_message(&row).map_err(failed("select message"))
}

fn scan_message(row: &PgRow) -> Result<Message, sqlx::Error> {
    let reply_id: Option<Uuid> = row.try_get(7)?;
    let reply_role: Option<String> = row.try_get(8)?;
    let reply_body: Option<String> = row.try_get(9)?;
    let emoji: Vec<String> = row.try_get(10)?;
    let roles: Vec<String> = row.try_get(11)?;
    let reply_to = match (reply_id, reply_role, reply_body) {
        (Some(id), Some(role), Some(body)) => Some(Reply {
            id,
            sender_role: parse_role(&role),
            body,
        }),
        _ => None,
    };
    Ok(Message {
        id: row.try_get(0)?,
        conversation_id: row.try_get(1)?,
        sender_id: row.try_get(2)?,
        sender_role: parse_role(row.try_get(3)?),
        body: row.try_get(4)?,
        created_at: row.try_get(5)?,
        booking_id: row.try_get(6)?,
        reply_to,
        reactions: emoji
            .into_iter()
            .zip(roles)
            .map(|(emoji, role)| Reaction {
                emoji,
                role: parse_role(&role),
            })
            .collect(),
        automatic: row.try_get(12)?,
        private: row.try_get(13)?,
        details: String::new(),
        image_key: row.try_get(14)?,
        image_url: String::new(),
        sticker: row.try_get(15)?,
    })
}

fn scan_summary(row: &PgRow) -> Result<Summary, sqlx::Error> {
    let participants = Participants {
        guest_id: row.try_get(3)?,
        host_id: row.try_get(4)?,
    };
    let role = parse_role(row.try_get(5)?);
    let booking_id: Option<Uuid> = row.try_get(15)?;
    let stay = match booking_id {
        Some(booking_id) => Some(Stay {
            booking_id,
            starts_on: row.try_get(16)?,
            ends_on: row.try_get(17)?,
            status: row.try_get(18)?,
        }),
        None => None,
    };
    Ok(Summary {
        id: row.try_get(0)?,
        listing_id: row.try_get(1)?,
        listing_title: row.try_get(2)?,
        role,
        counterparty_id: if role == Role::Host {
            participants.guest_id
        } else {
            participants.host_id
        },
        counterparty_name: row.try_get(6)?,
        counterparty_avatar_url: row.try_get(7)?,
        last_message_at: row.try_get(8)?,
        last_message_preview: row.try_get(9)?,
        unread_count: row.try_get(10)?,
        counterparty_reply_minutes: None,
        can_delete: row.try_get(11)?,
        pinned: row.try_get(12)?,
        stay_ended: row.try_get(13)?,
        stay,
        damage_reportable: row.try_get(14)?,
        booking_email_changed: row.try_get(19)?,
        participants,
    })
}

#[async_trait]
impl Store for PostgresMessageStore {
    async fn open(
        &self,
        actor_id: Uuid,
        new_id: Uuid,
        target: OpenTarget,
        now: DateTime<Utc>,
    ) -> Result<Uuid, Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let (participants, listing_id) = resolve_target(&mut tx, actor_id, target).await?;
        sqlx::query(ENSURE_ACCOUNT)
            .bind(actor_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure account"))?;
        sqlx::query(
            "INSERT INTO app.conversations (id, listing_id, guest_id, host_id, created_at)
			 VALUES ($1, $2, $3, $4, $5)
			 ON CONFLICT (listing_id, guest_id) DO NOTHING",
        )
        .bind(new_id)
        .bind(listing_id)
        .bind(participants.guest_id)
        .bind(participants.host_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(failed("insert conversation"))?;
        let conversation_id: Uuid = sqlx::query_scalar(
            "SELECT id FROM app.conversations WHERE listing_id = $1 AND guest_id = $2",
        )
        .bind(listing_id)
        .bind(participants.guest_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(failed("select conversation"))?;
        tx.commit().await?;
        Ok(conversation_id)
    }

    async fn get(&self, actor_id: Uuid, conversation_id: Uuid) -> Result<Summary, Error> {
        let select = failed("select conversation");
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&select)?;
        let row = sqlx::query(GET_SUMMARY.as_str())
            .bind(actor_id)
            .bind(conversation_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(&select)?
            .ok_or(Error::ConversationNotFound)?;
        let mut summary = scan_summary(&row).map_err(&select)?;
        summary.counterparty_reply_minutes = sqlx::query_scalar("SELECT app.reply_minutes($1)")
            .bind(summary.counterparty_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("select conversation: reply minutes"))?;
        tx.commit().await.map_err(&select)?;
        Ok(summary)
    }

    async fn list(&self, actor_id: Uuid) -> Result<Vec<Summary>, Error> {
        let list = failed("list conversations");
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&list)?;
        let rows = sqlx::query(LIST_SUMMARIES.as_str())
            .bind(actor_id)
            .bind(MAX_LISTED_THREADS)
            .fetch_all(&mut *tx)
            .await
            .map_err(&list)?;
        let summaries = rows
            .iter()
            .map(scan_summary)
            .collect::<Result<_, _>>()
            .map_err(&list)?;
        tx.commit().await.map_err(&list)?;
        Ok(summaries)
    }

    async fn messages(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        before: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<Vec<Message>, Error> {
        let list = failed("list messages");
        let mut tx = db::user_tx(&self.pool, actor_id).await.map_err(&list)?;
        require_participant(&mut tx, actor_id, conversation_id).await?;
        let rows = sqlx::query(LIST_MESSAGES)
            .bind(actor_id)
            .bind(conversation_id)
            .bind(before)
            .bind(limit)
            .fetch_all(&mut *tx)
            .await
            .map_err(&list)?;
        let messages = rows
            .iter()
            .map(scan_message)
            .collect::<Result<_, _>>()
            .map_err(&list)?;
        tx.commit().await.map_err(&list)?;
        Ok(messages)
    }

    async fn insert(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        draft: &Draft,
        now: DateTime<Utc>,
    ) -> Result<(Message, Participants, bool), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let participants = lock_participants(&mut tx, actor_id, conversation_id).await?;
        let update = if participants.host_id == actor_id {
            "UPDATE app.conversations
				 SET last_message_at = $2, last_message_preview = $3, host_read_at = $2
				 WHERE id = $1"
        } else {
            "UPDATE app.conversations
				 SET last_message_at = $2, last_message_preview = $3, guest_read_at = $2
				 WHERE id = $1"
        };
        let reply_to = Some(draft.reply_to_id).filter(|id| !id.is_nil());
        if let Some(reply_to) = reply_to {
            require_message_in(&mut tx, conversation_id, reply_to).await?;
        }
        let inserted = sqlx::query(
            "INSERT INTO app.messages (id, conversation_id, sender_id, body, created_at, reply_to_id, image_key, sticker)
			 VALUES ($1, $2, $3, $4, $5, $6, NULLIF($7, ''), NULLIF($8, ''))
			 ON CONFLICT DO NOTHING",
        )
        .bind(draft.id)
        .bind(conversation_id)
        .bind(actor_id)
        .bind(&draft.body)
        .bind(now)
        .bind(reply_to)
        .bind(&draft.image_key)
        .bind(&draft.sticker)
        .execute(&mut *tx)
        .await
        .map_err(failed("insert message"))?;
        let created = inserted.rows_affected() == 1;
        if created {
            sqlx::query(update)
                .bind(conversation_id)
                .bind(now)
                .bind(draft_preview(draft))
                .execute(&mut *tx)
                .await
                .map_err(failed("update conversation"))?;
            sqlx::query("SELECT app.queue_relay_message($1, $2)")
                .bind(draft.id)
                .bind(guest_mail::key(&draft.body))
                .execute(&mut *tx)
                .await
                .map_err(failed("queue the message for Hospitable"))?;
        }
        let taken = || Error::InvalidMessage("that message id is already taken".to_owned());
        let message = match select_message(&mut tx, conversation_id, draft.id).await {
            Ok(message) if message.sender_id == actor_id => message,
            Ok(_) | Err(Error::MessageNotFound) => return Err(taken()),
            Err(error) => return Err(error),
        };
        tx.commit().await?;
        Ok((message, participants, created))
    }

    async fn delete(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
    ) -> Result<(Participants, String), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let participants = lock_participants(&mut tx, actor_id, conversation_id).await?;
        let deleted = sqlx::query(
            "DELETE FROM app.messages WHERE id = $1 AND conversation_id = $2 AND sender_id = $3
			 RETURNING COALESCE(image_key, '')",
        )
        .bind(message_id)
        .bind(conversation_id)
        .bind(actor_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("delete message"))?
        .ok_or(Error::MessageNotFound)?;
        let image_key: String = deleted.try_get(0).map_err(failed("delete message"))?;
        sqlx::query(
            "UPDATE app.conversations c
			 SET last_message_at = latest.created_at, last_message_preview = left(latest.body, $2)
			 FROM (SELECT max(created_at) AS created_at,
			              (array_agg(CASE WHEN body <> '' THEN body WHEN sticker IS NULL THEN 'Photo' ELSE 'Sticker' END
			                        ORDER BY created_at DESC, id DESC))[1] AS body
			       FROM app.messages WHERE conversation_id = $1) latest
			 WHERE c.id = $1",
        )
        .bind(conversation_id)
        .bind(i32::try_from(PREVIEW_RUNES).unwrap_or(i32::MAX))
        .execute(&mut *tx)
        .await
        .map_err(failed("refresh conversation preview"))?;
        tx.commit().await?;
        Ok((participants, image_key))
    }

    async fn toggle_reaction(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        message_id: Uuid,
        reaction_id: Uuid,
        emoji: &str,
        now: DateTime<Utc>,
    ) -> Result<(Vec<Reaction>, Participants), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let participants = lock_participants(&mut tx, actor_id, conversation_id).await?;
        require_message_in(&mut tx, conversation_id, message_id).await?;
        sqlx::query(ENSURE_ACCOUNT)
            .bind(actor_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure account"))?;
        let removed = sqlx::query(
            "DELETE FROM app.message_reactions WHERE message_id = $1 AND account_id = $2 AND emoji = $3",
        )
        .bind(message_id)
        .bind(actor_id)
        .bind(emoji)
        .execute(&mut *tx)
        .await
        .map_err(failed("remove reaction"))?;
        if removed.rows_affected() == 0 {
            sqlx::query(
                "INSERT INTO app.message_reactions (id, message_id, account_id, emoji, created_at)
				 VALUES ($1, $2, $3, $4, $5)
				 ON CONFLICT (message_id, account_id, emoji) DO NOTHING",
            )
            .bind(reaction_id)
            .bind(message_id)
            .bind(actor_id)
            .bind(emoji)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(failed("add reaction"))?;
        }
        let message = select_message(&mut tx, conversation_id, message_id).await?;
        tx.commit().await?;
        Ok((message.reactions, participants))
    }

    async fn participants(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
    ) -> Result<Participants, Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let found: Option<(Uuid, Uuid)> = sqlx::query_as(
            "SELECT guest_id, host_id FROM app.conversations
			 WHERE id = $1 AND (guest_id = $2 OR host_id = $2)",
        )
        .bind(conversation_id)
        .bind(actor_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("select conversation"))?;
        let (guest_id, host_id) = found.ok_or(Error::ConversationNotFound)?;
        tx.commit().await?;
        Ok(Participants { guest_id, host_id })
    }

    async fn mark_read(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let marked = sqlx::query(
            "UPDATE app.conversations
			 SET guest_read_at = CASE WHEN guest_id = $2 THEN $3 ELSE guest_read_at END,
			     host_read_at = CASE WHEN host_id = $2 THEN $3 ELSE host_read_at END
			 WHERE id = $1 AND (guest_id = $2 OR host_id = $2)",
        )
        .bind(conversation_id)
        .bind(actor_id)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(failed("mark conversation read"))?;
        if marked.rows_affected() == 0 {
            return Err(Error::ConversationNotFound);
        }
        tx.commit().await?;
        Ok(())
    }

    async fn hide(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        now: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let participants = lock_participants(&mut tx, actor_id, conversation_id).await?;
        let stay_open: bool = sqlx::query_scalar(STAY_IS_OPEN)
            .bind(conversation_id)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("check open stay"))?;
        if stay_open {
            return Err(Error::StayStillOpen);
        }
        let hide = if participants.host_id == actor_id {
            "UPDATE app.conversations SET host_hidden_at = $2, host_read_at = $2 WHERE id = $1"
        } else {
            "UPDATE app.conversations SET guest_hidden_at = $2, guest_read_at = $2 WHERE id = $1"
        };
        sqlx::query(hide)
            .bind(conversation_id)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(failed("hide conversation"))?;
        tx.commit().await?;
        Ok(())
    }

    async fn set_pinned(
        &self,
        actor_id: Uuid,
        conversation_id: Uuid,
        pinned: bool,
        now: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, actor_id).await?;
        let participants = lock_participants(&mut tx, actor_id, conversation_id).await?;
        let pin = if participants.host_id == actor_id {
            "UPDATE app.conversations SET host_pinned_at = $2 WHERE id = $1"
        } else {
            "UPDATE app.conversations SET guest_pinned_at = $2 WHERE id = $1"
        };
        sqlx::query(pin)
            .bind(conversation_id)
            .bind(pinned.then_some(now))
            .execute(&mut *tx)
            .await
            .map_err(failed("pin conversation"))?;
        tx.commit().await?;
        Ok(())
    }
}

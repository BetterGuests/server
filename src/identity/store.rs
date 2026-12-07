use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::postgres::types::PgInterval;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use super::barcode_law::required_sides;
use super::{
    Action, AdultChecker, Assurance, AuditPurger, BIOMETRIC_POLICY_VERSION, DecisionReason,
    DeletionCandidate, Document, DocumentMarker, DocumentType, Error, FaceMatch, FaceMatchStatus,
    FaceScoreEraser, HANDOFF_LIFETIME, Handoff, Issuer, LegalHolder, NonceForgetter, NonceStore,
    Outcome, ReviewItem, ReviewReason, SESSION_LIFETIME, Session, Side, Started, State, Store,
    Submission, WorkerStore, hash_handoff_token, new_handoff_token, transition,
};
use crate::db;

pub(super) const MAX_QUEUE: i64 = 100;

macro_rules! select_sessions {
    ($rest:literal) => {
        concat!(
            "SELECT s.id, s.account_id, s.state, COALESCE(s.document_type, ''), s.expires_at, s.submitted_at,
	s.assurance, s.review_reasons, COALESCE(s.decision_reason, ''), s.decided_at, s.documents_deleted_at IS NOT NULL,
	s.created_at, COALESCE(s.issuing_country, ''), COALESCE(s.issuing_region, ''), s.document_expires_month,
	COALESCE((SELECT array_agg(d.side ORDER BY d.side) FROM app.identity_documents d WHERE d.session_id = s.id AND d.deleted_at IS NULL), '{}'),
	EXISTS (SELECT 1 FROM app.identity_handoffs h WHERE h.session_id = s.id AND h.used_at IS NOT NULL),
	s.policy_version FROM app.identity_sessions s ",
            $rest
        )
    };
}

#[derive(Clone)]
pub struct PostgresStore {
    pool: PgPool,
    now: fn() -> DateTime<Utc>,
}

impl PostgresStore {
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            now: Utc::now,
        }
    }

    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

fn decoded<T>(parsed: Option<T>, column: &str) -> Result<T, sqlx::Error> {
    parsed.ok_or_else(|| sqlx::Error::Decode(format!("unknown {column}").into()))
}

fn optional<T>(
    value: &str,
    parse: impl Fn(&str) -> Option<T>,
    column: &str,
) -> Result<Option<T>, sqlx::Error> {
    if value.is_empty() {
        return Ok(None);
    }
    decoded(parse(value), column).map(Some)
}

fn scan_session(row: &PgRow) -> Result<Session, sqlx::Error> {
    let state: String = row.try_get(2)?;
    let kind: String = row.try_get(3)?;
    let assurance: String = row.try_get(6)?;
    let reasons: Vec<String> = row.try_get(7)?;
    let decision: String = row.try_get(8)?;
    let sides: Vec<String> = row.try_get(15)?;
    Ok(Session {
        id: row.try_get(0)?,
        account_id: row.try_get(1)?,
        state: decoded(State::parse(&state), "state")?,
        document_type: optional(&kind, DocumentType::parse, "document type")?,
        expires_at: row.try_get(4)?,
        submitted_at: row.try_get(5)?,
        assurance: decoded(Assurance::parse(&assurance), "assurance")?,
        review_reasons: reasons
            .iter()
            .map(|reason| decoded(ReviewReason::parse(reason), "review reason"))
            .collect::<Result<_, _>>()?,
        decision_reason: optional(&decision, DecisionReason::parse, "decision reason")?,
        decided_at: row.try_get(9)?,
        documents_gone: row.try_get(10)?,
        created_at: row.try_get(11)?,
        issuing_country: row.try_get(12)?,
        issuing_region: row.try_get(13)?,
        document_expires: row.try_get(14)?,
        sides_uploaded: sides
            .iter()
            .map(|side| decoded(Side::parse(side), "side"))
            .collect::<Result<_, _>>()?,
        phone_connected: row.try_get(16)?,
        policy_version: row.try_get(17)?,
        selfie_required: false,
    })
}

fn found_session(row: Option<PgRow>) -> Result<Session, Error> {
    let row = row.ok_or(Error::NotFound)?;
    Ok(scan_session(&row)?)
}

async fn audit(
    connection: &mut PgConnection,
    session_id: Option<Uuid>,
    account_id: Uuid,
    actor_id: Uuid,
    event: &str,
    detail: &str,
) -> Result<(), Error> {
    let nullable = |id: Uuid| (!id.is_nil()).then_some(id);
    sqlx::query("INSERT INTO app.identity_audit_events (id, session_id, account_id, actor_id, event, detail) VALUES ($1, $2, $3, $4, $5, $6)")
        .bind(Uuid::new_v4())
        .bind(session_id.and_then(nullable))
        .bind(nullable(account_id))
        .bind(nullable(actor_id))
        .bind(event)
        .bind(detail)
        .execute(connection)
        .await?;
    Ok(())
}

async fn lock_session(connection: &mut PgConnection, session_id: Uuid) -> Result<Session, Error> {
    let row = sqlx::query(select_sessions!("WHERE s.id = $1 FOR UPDATE OF s"))
        .bind(session_id)
        .fetch_optional(connection)
        .await?;
    found_session(row)
}

async fn read_session(connection: &mut PgConnection, session_id: Uuid) -> Result<Session, Error> {
    let row = sqlx::query(select_sessions!("WHERE s.id = $1"))
        .bind(session_id)
        .fetch_optional(connection)
        .await?;
    found_session(row)
}

async fn advance(
    connection: &mut PgConnection,
    session: &Session,
    action: Action,
) -> Result<State, Error> {
    let next = transition(session.state, action)?;
    sqlx::query("UPDATE app.identity_sessions SET state = $2, updated_at = now() WHERE id = $1")
        .bind(session.id)
        .bind(next.as_str())
        .execute(connection)
        .await?;
    Ok(next)
}

async fn list_documents(
    connection: &mut PgConnection,
    session_id: Uuid,
) -> Result<Vec<Document>, Error> {
    let rows = sqlx::query(
        "SELECT id, session_id, side, object_key, size_bytes, width, height, quality, created_at, deleted_at IS NOT NULL
		 FROM app.identity_documents WHERE session_id = $1 ORDER BY side",
    )
    .bind(session_id)
    .fetch_all(connection)
    .await?;
    let documents = rows
        .iter()
        .map(|row| {
            let side: String = row.try_get(2)?;
            let quality: serde_json::Value = row.try_get(7)?;
            Ok(Document {
                id: row.try_get(0)?,
                session_id: row.try_get(1)?,
                side: decoded(Side::parse(&side), "side")?,
                object_key: row.try_get(3)?,
                size_bytes: row.try_get(4)?,
                width: row.try_get(5)?,
                height: row.try_get(6)?,
                quality: serde_json::from_value(quality)
                    .map_err(|error| sqlx::Error::Decode(Box::new(error)))?,
                created_at: row.try_get(8)?,
                deleted: row.try_get(9)?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(documents)
}

async fn require_admin(connection: &mut PgConnection) -> Result<(), Error> {
    let admin: bool = sqlx::query_scalar("SELECT app.is_admin()")
        .fetch_one(connection)
        .await?;
    if !admin {
        return Err(Error::NotReviewer);
    }
    Ok(())
}

async fn save_face_match(
    connection: &mut PgConnection,
    session_id: Uuid,
    found: Option<&FaceMatch>,
) -> Result<(), Error> {
    let Some(found) = found else {
        return Ok(());
    };
    sqlx::query("UPDATE app.identity_sessions SET face_status = $2, face_score = $3, face_several_in_selfie = $4 WHERE id = $1")
        .bind(session_id)
        .bind(found.status.as_str())
        .bind(found.score)
        .bind(found.several_faces_in_selfie)
        .execute(connection)
        .await?;
    Ok(())
}

async fn read_face_match(
    connection: &mut PgConnection,
    session_id: Uuid,
) -> Result<Option<FaceMatch>, Error> {
    let row = sqlx::query("SELECT face_status, face_score::float8, COALESCE(face_several_in_selfie, false) FROM app.identity_sessions WHERE id = $1")
        .bind(session_id)
        .fetch_one(connection)
        .await?;
    let status: Option<String> = row.try_get(0)?;
    let Some(status) = status else {
        return Ok(None);
    };
    Ok(Some(FaceMatch::stored(
        decoded(FaceMatchStatus::parse(&status), "face status")?,
        row.try_get(1)?,
        row.try_get(2)?,
    )))
}

fn interval(span: Duration) -> Result<PgInterval, Error> {
    Ok(PgInterval {
        months: 0,
        days: 0,
        microseconds: i64::try_from(span.as_micros())
            .map_err(|error| Error::Internal(error.to_string()))?,
    })
}

async fn already_sent(
    connection: &mut PgConnection,
    account_id: Uuid,
    session_id: Uuid,
) -> Result<(Session, bool), Error> {
    match read_session(connection, session_id).await {
        Ok(current) if current.account_id == account_id => {
            let sent = matches!(current.state, State::Processing | State::ManualReview);
            Ok((current, sent))
        }
        _ => Err(Error::NotFound),
    }
}

fn unsent(session: Session) -> Submission {
    Submission {
        session,
        documents: Vec::new(),
        started: false,
    }
}

#[async_trait]
impl Store for PostgresStore {
    async fn start(&self, account_id: Uuid, policy_version: &str) -> Result<Started, Error> {
        let (token, hash) = new_handoff_token()?;
        let now = (self.now)();
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let busy: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM app.identity_sessions WHERE account_id = $1 AND state IN ('processing', 'manual_review'))")
            .bind(account_id)
            .fetch_one(&mut *tx)
            .await?;
        if busy {
            return Err(Error::InvalidTransition(
                "a submitted check is still being reviewed".to_owned(),
            ));
        }
        let replaced: Vec<Uuid> = sqlx::query_scalar(
            "UPDATE app.identity_sessions SET state = 'cancelled', updated_at = now()
			WHERE account_id = $1 AND state IN ('awaiting_document', 'document_received') RETURNING id",
        )
        .bind(account_id)
        .fetch_all(&mut *tx)
        .await?;
        for old in replaced {
            audit(
                &mut tx,
                Some(old),
                account_id,
                account_id,
                "session_replaced",
                "",
            )
            .await?;
        }
        let session_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO app.identity_sessions (id, account_id, state, policy_version, consented_at, expires_at)
			 VALUES ($1, $2, 'awaiting_document', $3, $4, $5)",
        )
        .bind(session_id)
        .bind(account_id)
        .bind(policy_version)
        .bind(now)
        .bind(now + SESSION_LIFETIME)
        .execute(&mut *tx)
        .await?;
        let handoff_until = now + HANDOFF_LIFETIME;
        sqlx::query("INSERT INTO app.identity_handoffs (session_id, account_id, token_hash, expires_at) VALUES ($1, $2, $3, $4)")
            .bind(session_id)
            .bind(account_id)
            .bind(hash)
            .bind(handoff_until)
            .execute(&mut *tx)
            .await?;
        audit(
            &mut tx,
            Some(session_id),
            account_id,
            account_id,
            "session_started",
            &format!("policy {policy_version}"),
        )
        .await?;
        let session = read_session(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok(Started {
            session,
            handoff_token: token,
            handoff_until,
        })
    }

    async fn claim(&self, account_id: Uuid, token: &str) -> Result<Session, Error> {
        let now = (self.now)();
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let row = sqlx::query("SELECT session_id, account_id, token_hash, expires_at, used_at FROM app.identity_handoffs WHERE token_hash = $1 FOR UPDATE")
            .bind(hash_handoff_token(token))
            .fetch_optional(&mut *tx)
            .await?;
        let Some(row) = row else {
            audit(
                &mut tx,
                None,
                account_id,
                account_id,
                "handoff_refused",
                "unknown or other account",
            )
            .await?;
            tx.commit().await?;
            return Err(Error::HandoffInvalid);
        };
        let handoff = Handoff {
            session_id: row.try_get(0)?,
            account_id: row.try_get(1)?,
            hash: row.try_get(2)?,
            expires_at: row.try_get(3)?,
            used_at: row.try_get(4)?,
        };
        if let Err(refusal) = handoff.redeemable(token, account_id, now) {
            audit(
                &mut tx,
                Some(handoff.session_id),
                account_id,
                account_id,
                "handoff_refused",
                "expired or used",
            )
            .await?;
            tx.commit().await?;
            return Err(refusal);
        }
        let session = lock_session(&mut tx, handoff.session_id).await?;
        if !matches!(
            session.state,
            State::AwaitingDocument | State::DocumentReceived
        ) {
            tx.commit().await?;
            return Err(Error::HandoffInvalid);
        }
        sqlx::query("UPDATE app.identity_handoffs SET used_at = $2 WHERE session_id = $1")
            .bind(handoff.session_id)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        audit(
            &mut tx,
            Some(session.id),
            account_id,
            account_id,
            "phone_connected",
            "",
        )
        .await?;
        let claimed = read_session(&mut tx, session.id).await?;
        tx.commit().await?;
        Ok(claimed)
    }

    async fn session(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let found = read_session(&mut tx, session_id).await?;
        if found.account_id != account_id {
            return Err(Error::NotFound);
        }
        tx.commit().await?;
        Ok(found)
    }

    async fn latest(&self, account_id: Uuid) -> Result<Session, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let row = sqlx::query(select_sessions!(
            "
			WHERE s.account_id = $1 ORDER BY s.created_at DESC LIMIT 1"
        ))
        .bind(account_id)
        .fetch_optional(&mut *tx)
        .await?;
        let found = found_session(row)?;
        tx.commit().await?;
        Ok(found)
    }

    async fn save_document(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        kind: DocumentType,
        document: &Document,
    ) -> Result<Option<String>, Error> {
        if !kind.valid() {
            return Err(Error::UnknownDocument);
        }
        if document.side != Side::Selfie && !document.side.fits(kind) {
            return Err(Error::WrongSide);
        }
        let quality = serde_json::to_value(&document.quality)
            .map_err(|error| Error::Internal(error.to_string()))?;
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let session = lock_session(&mut tx, session_id).await?;
        if session.account_id != account_id {
            return Err(Error::NotFound);
        }
        if (self.now)() >= session.expires_at {
            return Err(Error::InvalidTransition("the session expired".to_owned()));
        }
        if document.side == Side::Selfie && session.policy_version != BIOMETRIC_POLICY_VERSION {
            return Err(Error::BiometricConsent);
        }
        if session.document_type.is_some_and(|current| current != kind) {
            return Err(Error::DocumentChanged);
        }
        transition(session.state, Action::Upload)?;
        let replaced: Option<String> = sqlx::query_scalar("SELECT object_key FROM app.identity_documents WHERE session_id = $1 AND side = $2 AND deleted_at IS NULL")
            .bind(session_id)
            .bind(document.side.as_str())
            .fetch_optional(&mut *tx)
            .await?;
        if replaced.is_none() {
            sqlx::query(
                "INSERT INTO app.identity_documents (id, session_id, account_id, side, object_key, size_bytes, width, height, quality)
				 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
            )
            .bind(document.id)
            .bind(session_id)
            .bind(account_id)
            .bind(document.side.as_str())
            .bind(&document.object_key)
            .bind(document.size_bytes)
            .bind(document.width)
            .bind(document.height)
            .bind(&quality)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE app.identity_documents SET object_key = $3, size_bytes = $4, width = $5, height = $6, quality = $7, created_at = now()
				 WHERE session_id = $1 AND side = $2",
            )
            .bind(session_id)
            .bind(document.side.as_str())
            .bind(&document.object_key)
            .bind(document.size_bytes)
            .bind(document.width)
            .bind(document.height)
            .bind(&quality)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE app.identity_sessions SET document_type = $2, updated_at = now() WHERE id = $1",
        )
        .bind(session_id)
        .bind(kind.as_str())
        .execute(&mut *tx)
        .await?;
        advance(&mut tx, &session, Action::Upload).await?;
        audit(
            &mut tx,
            Some(session_id),
            account_id,
            account_id,
            "document_uploaded",
            document.side.as_str(),
        )
        .await?;
        tx.commit().await?;
        Ok(replaced)
    }

    async fn submit(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        issuer: &Issuer,
    ) -> Result<Submission, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let (current, sent) = already_sent(&mut tx, account_id, session_id).await?;
        if sent {
            tx.commit().await?;
            return Ok(unsent(current));
        }
        let session = match lock_session(&mut tx, session_id).await {
            Err(Error::NotFound) => {
                let (current, sent) = already_sent(&mut tx, account_id, session_id).await?;
                if !sent {
                    return Err(Error::NotFound);
                }
                tx.commit().await?;
                return Ok(unsent(current));
            }
            locked => locked?,
        };
        if matches!(session.state, State::Processing | State::ManualReview) {
            tx.commit().await?;
            return Ok(unsent(session));
        }
        let missing = required_sides(session.document_type, issuer)
            .iter()
            .any(|side| !session.sides_uploaded.contains(side));
        let kind = match session.document_type {
            Some(kind) if !missing => kind,
            _ => return Err(Error::SidesMissing),
        };
        transition(session.state, Action::Submit)?;
        sqlx::query("UPDATE app.identity_sessions SET state = 'processing', submitted_at = now(), updated_at = now() WHERE id = $1")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        audit(
            &mut tx,
            Some(session_id),
            account_id,
            account_id,
            "submitted",
            kind.as_str(),
        )
        .await?;
        let documents = list_documents(&mut tx, session_id).await?;
        let session = read_session(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok(Submission {
            session,
            documents,
            started: true,
        })
    }

    async fn record_outcome(
        &self,
        account_id: Uuid,
        session_id: Uuid,
        action: Action,
        outcome: &Outcome,
    ) -> Result<Session, Error> {
        let signals = serde_json::Value::Object(outcome.signals.clone());
        let reasons: Vec<&str> = outcome
            .reasons
            .iter()
            .map(|reason| reason.as_str())
            .collect();
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let session = lock_session(&mut tx, session_id).await?;
        let next = transition(session.state, action)?;
        save_face_match(&mut tx, session_id, outcome.face.as_ref()).await?;
        sqlx::query(
            "UPDATE app.identity_sessions SET state = $2, assurance = $3, review_reasons = $4, signals = $5,
			        issuing_country = NULLIF($6, ''), issuing_region = NULLIF($7, ''), document_expires_month = $8, updated_at = now()
			 WHERE id = $1",
        )
        .bind(session_id)
        .bind(next.as_str())
        .bind(outcome.assurance.as_str())
        .bind(reasons)
        .bind(signals)
        .bind(&outcome.issuing_country)
        .bind(&outcome.issuing_region)
        .bind(outcome.document_expires)
        .execute(&mut *tx)
        .await?;
        audit(
            &mut tx,
            Some(session_id),
            account_id,
            account_id,
            "processed",
            outcome.assurance.as_str(),
        )
        .await?;
        let updated = read_session(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok(updated)
    }

    async fn cancel(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let session = lock_session(&mut tx, session_id).await?;
        if session.account_id != account_id {
            return Err(Error::NotFound);
        }
        advance(&mut tx, &session, Action::Cancel).await?;
        audit(
            &mut tx,
            Some(session_id),
            account_id,
            account_id,
            "cancelled",
            "",
        )
        .await?;
        let updated = read_session(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok(updated)
    }

    async fn review_queue(&self, reviewer_id: Uuid, limit: i64) -> Result<Vec<Session>, Error> {
        let limit = limit.clamp(1, MAX_QUEUE);
        let mut tx = db::user_tx(&self.pool, reviewer_id).await?;
        require_admin(&mut tx).await?;
        let rows = sqlx::query(select_sessions!(
            "
			WHERE s.state = 'manual_review' ORDER BY s.submitted_at LIMIT $1"
        ))
        .bind(limit)
        .fetch_all(&mut *tx)
        .await?;
        let queue = rows
            .iter()
            .map(scan_session)
            .collect::<Result<Vec<_>, _>>()?;
        tx.commit().await?;
        Ok(queue)
    }

    async fn review_item(&self, reviewer_id: Uuid, session_id: Uuid) -> Result<ReviewItem, Error> {
        let mut tx = db::user_tx(&self.pool, reviewer_id).await?;
        require_admin(&mut tx).await?;
        let session = read_session(&mut tx, session_id).await?;
        if session.account_id == reviewer_id {
            return Err(Error::OwnReview);
        }
        let documents = list_documents(&mut tx, session_id).await?;
        let face_match = if session.policy_version == BIOMETRIC_POLICY_VERSION {
            read_face_match(&mut tx, session_id).await?
        } else {
            None
        };
        audit(
            &mut tx,
            Some(session_id),
            session.account_id,
            reviewer_id,
            "review_opened",
            "",
        )
        .await?;
        tx.commit().await?;
        Ok(ReviewItem {
            session,
            documents,
            face_match,
        })
    }

    async fn review_document(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        document_id: Uuid,
    ) -> Result<Document, Error> {
        let mut tx = db::user_tx(&self.pool, reviewer_id).await?;
        require_admin(&mut tx).await?;
        let session = read_session(&mut tx, session_id).await?;
        if session.account_id == reviewer_id {
            return Err(Error::OwnReview);
        }
        if session.state != State::ManualReview {
            return Err(Error::InvalidTransition(
                "photos can only be viewed while a check waits for review".to_owned(),
            ));
        }
        let document = list_documents(&mut tx, session_id)
            .await?
            .into_iter()
            .find(|document| document.id == document_id)
            .ok_or(Error::NotFound)?;
        if document.deleted {
            return Err(Error::DocumentsUnloaded);
        }
        audit(
            &mut tx,
            Some(session_id),
            session.account_id,
            reviewer_id,
            "document_viewed",
            document.side.as_str(),
        )
        .await?;
        tx.commit().await?;
        Ok(document)
    }

    async fn decide(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        action: Action,
        reason: DecisionReason,
    ) -> Result<Session, Error> {
        let allowed = match action {
            Action::Approve => reason == DecisionReason::DocumentReviewed,
            Action::Reject => reason.rejects(),
            Action::Revoke => reason == DecisionReason::RevokedByTeam || reason.rejects(),
            _ => false,
        };
        if !allowed {
            return Err(Error::DecisionReason);
        }
        let mut tx = db::user_tx(&self.pool, reviewer_id).await?;
        require_admin(&mut tx).await?;
        let current = read_session(&mut tx, session_id).await?;
        if current.account_id == reviewer_id {
            return Err(Error::OwnReview);
        }
        let session = match lock_session(&mut tx, session_id).await {
            Err(Error::NotFound) => {
                return Err(Error::InvalidTransition(format!(
                    "{} can't be decided now",
                    current.state
                )));
            }
            locked => locked?,
        };
        let next = transition(session.state, action)?;
        sqlx::query("UPDATE app.identity_sessions SET state = $2, decided_by = $3, decided_at = now(), decision_reason = $4, updated_at = now() WHERE id = $1")
            .bind(session_id)
            .bind(next.as_str())
            .bind(reviewer_id)
            .bind(reason.as_str())
            .execute(&mut *tx)
            .await?;
        let record = match action {
            Action::Approve => Some("SELECT app.record_native_verification($1)"),
            Action::Revoke => Some("SELECT app.revoke_native_verification($1)"),
            _ => None,
        };
        if let Some(record) = record {
            sqlx::query(record)
                .bind(session_id)
                .execute(&mut *tx)
                .await?;
        }
        audit(
            &mut tx,
            Some(session_id),
            session.account_id,
            reviewer_id,
            &format!("decided_{next}"),
            reason.as_str(),
        )
        .await?;
        let decided_session = read_session(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok(decided_session)
    }

    async fn auto_approve(&self, account_id: Uuid, session_id: Uuid) -> Result<Session, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        sqlx::query("SELECT app.identity_auto_approve($1)")
            .bind(session_id)
            .execute(&mut *tx)
            .await?;
        let approved = read_session(&mut tx, session_id).await?;
        tx.commit().await?;
        Ok(approved)
    }

    fn adult_checker(&self) -> Option<&dyn AdultChecker> {
        Some(self)
    }

    fn document_marker(&self) -> Option<&dyn DocumentMarker> {
        Some(self)
    }

    fn legal_holder(&self) -> Option<&dyn LegalHolder> {
        Some(self)
    }
}

#[async_trait]
impl AdultChecker for PostgresStore {
    async fn adult_confirmed(&self, account_id: Uuid) -> Result<bool, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let adult = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM app.age_confirmations
			WHERE account_id = $1 AND date_of_birth <= current_date - interval '18 years')",
        )
        .bind(account_id)
        .fetch_one(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(adult)
    }
}

#[async_trait]
impl LegalHolder for PostgresStore {
    async fn set_legal_hold(
        &self,
        reviewer_id: Uuid,
        session_id: Uuid,
        hold: bool,
        reason: &str,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, reviewer_id).await?;
        require_admin(&mut tx).await?;
        let found: bool =
            sqlx::query_scalar("SELECT app.identity_set_legal_hold($1, $2, NULLIF($3, ''))")
                .bind(session_id)
                .bind(hold)
                .bind(reason)
                .fetch_one(&mut *tx)
                .await?;
        if !found {
            return Err(Error::NotFound);
        }
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl DocumentMarker for PostgresStore {
    async fn mark_deleted(&self, document_id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.mark_identity_document_deleted($1)")
            .bind(document_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

#[async_trait]
impl WorkerStore for PostgresStore {
    async fn close_stale(&self, review_limit: Duration) -> Result<i32, Error> {
        Ok(
            sqlx::query_scalar("SELECT app.identity_close_stale_sessions($1)")
                .bind(interval(review_limit)?)
                .fetch_one(&self.pool)
                .await?,
        )
    }

    async fn documents_to_delete(&self, batch: i32) -> Result<Vec<DeletionCandidate>, Error> {
        let rows = sqlx::query(
            "SELECT document_id, session_id, object_key FROM app.identity_documents_to_delete($1)",
        )
        .bind(batch)
        .fetch_all(&self.pool)
        .await?;
        let candidates = rows
            .iter()
            .map(|row| {
                Ok(DeletionCandidate {
                    document_id: row.try_get(0)?,
                    session_id: row.try_get(1)?,
                    object_key: row.try_get(2)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()?;
        Ok(candidates)
    }

    fn audit_purger(&self) -> Option<&dyn AuditPurger> {
        Some(self)
    }

    fn nonce_forgetter(&self) -> Option<&dyn NonceForgetter> {
        Some(self)
    }

    fn face_score_eraser(&self) -> Option<&dyn FaceScoreEraser> {
        Some(self)
    }
}

#[async_trait]
impl FaceScoreEraser for PostgresStore {
    async fn erase_face_scores(&self) -> Result<i32, Error> {
        Ok(
            sqlx::query_scalar("SELECT app.identity_erase_face_scores()")
                .fetch_one(&self.pool)
                .await?,
        )
    }
}

#[async_trait]
impl AuditPurger for PostgresStore {
    async fn purge_audit(&self, keep: Duration) -> Result<i32, Error> {
        Ok(sqlx::query_scalar("SELECT app.identity_purge_audit($1)")
            .bind(interval(keep)?)
            .fetch_one(&self.pool)
            .await?)
    }
}

#[async_trait]
impl NonceStore for PostgresStore {
    async fn remember_nonce(&self, nonce: &str) -> Result<bool, Error> {
        Ok(sqlx::query_scalar("SELECT app.identity_remember_nonce($1)")
            .bind(nonce)
            .fetch_one(&self.pool)
            .await?)
    }
}

#[async_trait]
impl NonceForgetter for PostgresStore {
    async fn forget_old_nonces(&self) -> Result<i32, Error> {
        Ok(
            sqlx::query_scalar("SELECT app.identity_forget_old_nonces()")
                .fetch_one(&self.pool)
                .await?,
        )
    }
}

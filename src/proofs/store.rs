use std::collections::HashMap;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::*;
use crate::db;

const UNIQUE_VIOLATION: &str = "23505";

macro_rules! proof_columns {
    () => {
        "
	p.id, p.listing_id, p.host_id, p.document_type, CASE WHEN p.file_deleted_at IS NULL THEN coalesce(p.object_key, '') ELSE '' END,
	coalesce(p.content_type, ''),
	coalesce(p.size_bytes, 0),
	p.status, coalesce(p.rejection_reason, ''), p.reviewed_by, p.reviewed_at, p.created_at, p.updated_at,
	p.address_key, p.unit_key,
	p.relationship, coalesce(p.owner_name, ''), coalesce(p.owner_contact, ''),
	coalesce(to_char(p.authority_expires_on, 'YYYY-MM-DD'), ''),
	p.auto_approved_at IS NOT NULL"
    };
}

fn failed(context: &'static str) -> impl Fn(sqlx::Error) -> Error {
    move |error| Error::Context(context, Box::new(error))
}

fn scan_proof(row: &PgRow) -> Result<Proof, sqlx::Error> {
    Ok(Proof {
        id: row.try_get(0)?,
        listing_id: row.try_get(1)?,
        host_id: row.try_get(2)?,
        document_type: row.try_get(3)?,
        object_key: row.try_get(4)?,
        content_type: row.try_get(5)?,
        size_bytes: row.try_get(6)?,
        status: row.try_get(7)?,
        rejection_reason: row.try_get(8)?,
        reviewed_by: row.try_get(9)?,
        reviewed_at: row.try_get(10)?,
        created_at: row.try_get(11)?,
        updated_at: row.try_get(12)?,
        address_key: row.try_get(13)?,
        unit_key: row.try_get(14)?,
        relationship: row.try_get(15)?,
        owner_name: row.try_get(16)?,
        owner_contact: row.try_get(17)?,
        expires_on: row.try_get(18)?,
        auto_approved: row.try_get(19)?,
        attachments: Vec::new(),
    })
}

fn scan_review_item(row: &PgRow) -> Result<ReviewItem, sqlx::Error> {
    let scanned_at: Option<DateTime<Utc>> = row.try_get(33)?;
    let scan = DocumentScan {
        scanned_at: scanned_at.unwrap_or_default(),
        found_name: row.try_get(34)?,
        name_verdict: row.try_get(35)?,
        address_matched: row.try_get(36)?,
        error: row.try_get(37)?,
    };
    let mut item = ReviewItem {
        proof: scan_proof(row)?,
        listing_title: row.try_get(20)?,
        address_line1: row.try_get(21)?,
        address_line2: row.try_get(22)?,
        city: row.try_get(23)?,
        region: row.try_get(24)?,
        postal_code: row.try_get(25)?,
        country_code: row.try_get(26)?,
        id_first_name: row.try_get(27)?,
        id_middle_name: row.try_get(28)?,
        id_last_name: row.try_get(29)?,
        id_name_suffix: row.try_get(30)?,
        host_name: row.try_get(31)?,
        cover_key: row.try_get(32)?,
        scan: scanned_at.map(|_| scan),
        withdrawn: row.try_get(38)?,
        erasing: row.try_get(39)?,
        overturn_note: row.try_get(40)?,
        ..ReviewItem::default()
    };
    if item.erasing {
        item.proof.object_key.clear();
    }
    Ok(item)
}

#[derive(Clone)]
pub struct PostgresProofStore {
    pool: PgPool,
}

impl PostgresProofStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }

    async fn list_for_review(
        &self,
        admin_id: Uuid,
        status: &'static str,
    ) -> Result<Vec<ReviewItem>, Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let rows = sqlx::query(concat!(
            "
			SELECT ",
            proof_columns!(),
            ",
				l.title, coalesce(l.address_line1, ''), coalesce(l.address_line2, ''), l.city,
				coalesce(l.region, ''), coalesce(l.postal_code, ''), l.country_code,
				coalesce(n.first_name, ''), coalesce(n.middle_name, ''), coalesce(n.last_name, ''), coalesce(n.suffix, ''),
				coalesce(l.host_name, ''),
				coalesce((SELECT ph.object_key FROM app.listing_photos ph
				          WHERE ph.listing_id = l.id AND ph.screening = 'passed' ORDER BY ph.position LIMIT 1), ''),
				sc.scanned_at, coalesce(sc.found_name, ''), coalesce(sc.name_verdict, ''),
				coalesce(sc.address_matched, false), coalesce(sc.scan_error, ''),
				p.revoked_at IS NOT NULL, p.file_erase_requested_at IS NOT NULL, coalesce(p.overturn_note, '')
			FROM app.property_proofs p
			JOIN app.listings l ON l.id = p.listing_id
			LEFT JOIN app.property_proof_scans sc ON sc.proof_id = p.id
			LEFT JOIN LATERAL (
				SELECT first_name, middle_name, last_name, suffix
				FROM app.identity_names
				WHERE account_id = p.host_id
				ORDER BY verified_at DESC, verification_id
				LIMIT 1
			) n ON true
			WHERE p.status = $1
			ORDER BY CASE WHEN p.status = 'submitted' THEN p.created_at END, p.reviewed_at DESC, p.id
			LIMIT 200"
        ))
        .bind(status)
        .fetch_all(&mut *tx)
        .await
        .map_err(failed("query proofs for review"))?;
        let mut items = rows
            .iter()
            .map(scan_review_item)
            .collect::<Result<Vec<_>, _>>()
            .map_err(failed("scan proof for review"))?;
        attach_to(&mut tx, &mut items).await?;
        tx.commit().await?;
        Ok(items)
    }

    async fn admin_action(&self, admin_id: Uuid) -> Result<db::Tx, Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        sqlx::query("INSERT INTO app.accounts (id) VALUES ($1) ON CONFLICT (id) DO NOTHING")
            .bind(admin_id)
            .execute(&mut *tx)
            .await
            .map_err(failed("ensure account"))?;
        Ok(tx)
    }
}

async fn attach_to(tx: &mut db::Tx, items: &mut [ReviewItem]) -> Result<(), Error> {
    let positions: HashMap<Uuid, usize> = items
        .iter()
        .enumerate()
        .map(|(index, item)| (item.proof.id, index))
        .collect();
    let ids: Vec<Uuid> = items.iter().map(|item| item.proof.id).collect();
    let rows = sqlx::query(
        "
		SELECT proof_id, id, kind, CASE WHEN file_deleted_at IS NULL THEN object_key ELSE '' END
		FROM app.property_proof_attachments
		WHERE proof_id = ANY($1)
		ORDER BY kind",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await
    .map_err(failed("query proof attachments"))?;
    for row in rows {
        let scanned = || -> Result<(Uuid, Attachment), sqlx::Error> {
            Ok((
                row.try_get(0)?,
                Attachment {
                    id: row.try_get(1)?,
                    kind: row.try_get(2)?,
                    object_key: row.try_get(3)?,
                    ..Attachment::default()
                },
            ))
        };
        let (proof_id, attachment) = scanned().map_err(failed("scan proof attachment"))?;
        if let Some(&index) = positions.get(&proof_id) {
            items[index].proof.attachments.push(attachment);
        }
    }
    Ok(())
}

fn rejected_outcome(action: &'static str, outcome: String) -> Result<(), Error> {
    match outcome.as_str() {
        "done" => Ok(()),
        "forbidden" => Err(Error::NotAdmin),
        "not_found" => Err(Error::ProofNotFound),
        "wrong_state" => Err(Error::NotRejected),
        "erased" => Err(Error::DocumentErased),
        "expired" => Err(Error::AuthorityExpired),
        "superseded" => Err(Error::Superseded),
        _ => Err(Error::UnknownOutcome(action, outcome)),
    }
}

#[async_trait]
impl Store for PostgresProofStore {
    async fn listing_host(&self, acting_id: Uuid, listing_id: Uuid) -> Result<Uuid, Error> {
        let mut tx = db::user_tx(&self.pool, acting_id).await?;
        let host_id: Option<Uuid> =
            sqlx::query_scalar("SELECT host_id FROM app.listings WHERE id = $1")
                .bind(listing_id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(failed("find listing host"))?;
        let host_id = host_id.ok_or(Error::ListingNotFound)?;
        tx.commit().await?;
        Ok(host_id)
    }

    async fn save(&self, proof: &Proof) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, proof.host_id).await?;
        let inserted = sqlx::query(
            "
			INSERT INTO app.property_proofs (
				id, listing_id, host_id, document_type, object_key, content_type, size_bytes,
				address_key, unit_key, status, created_at, updated_at,
				relationship, owner_name, owner_contact, authority_expires_on
			)
			SELECT $1, l.id, l.host_id, $2, $3, $4, $5, l.address_key, l.unit_key, 'submitted', $6, $6,
				$9, NULLIF($10, ''), NULLIF($11, ''), NULLIF($12, '')::date
			FROM app.listings l
			WHERE l.id = $7 AND l.host_id = $8",
        )
        .bind(proof.id)
        .bind(&proof.document_type)
        .bind(&proof.object_key)
        .bind(&proof.content_type)
        .bind(proof.size_bytes)
        .bind(proof.created_at)
        .bind(proof.listing_id)
        .bind(proof.host_id)
        .bind(&proof.relationship)
        .bind(&proof.owner_name)
        .bind(&proof.owner_contact)
        .bind(&proof.expires_on)
        .execute(&mut *tx)
        .await;
        let inserted = match inserted {
            Err(error) if db::error_code(&error).as_deref() == Some(UNIQUE_VIOLATION) => {
                return Err(Error::ProofPending);
            }
            other => other.map_err(failed("insert property proof"))?,
        };
        if inserted.rows_affected() == 0 {
            return Err(Error::ListingNotFound);
        }
        for attachment in &proof.attachments {
            sqlx::query(
                "
				INSERT INTO app.property_proof_attachments (id, proof_id, host_id, kind, object_key, content_type, size_bytes)
				VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(attachment.id)
            .bind(proof.id)
            .bind(proof.host_id)
            .bind(&attachment.kind)
            .bind(&attachment.object_key)
            .bind(&attachment.content_type)
            .bind(attachment.size_bytes)
            .execute(&mut *tx)
            .await
            .map_err(failed("insert proof attachment"))?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn latest(&self, acting_id: Uuid, listing_id: Uuid) -> Result<Option<Proof>, Error> {
        let mut tx = db::user_tx(&self.pool, acting_id).await?;
        let row = sqlx::query(concat!(
            "
			SELECT ",
            proof_columns!(),
            "
			FROM app.property_proofs p
			WHERE p.listing_id = $1 AND p.host_id = $2
			ORDER BY p.created_at DESC, p.id
			LIMIT 1"
        ))
        .bind(listing_id)
        .bind(acting_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("read latest proof"))?;
        let proof = row
            .as_ref()
            .map(scan_proof)
            .transpose()
            .map_err(failed("read latest proof"))?;
        tx.commit().await?;
        Ok(proof)
    }

    async fn is_admin(&self, account_id: Uuid) -> Result<bool, Error> {
        let mut tx = db::user_tx(&self.pool, account_id).await?;
        let admin = sqlx::query_scalar("SELECT app.is_admin()")
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(admin)
    }

    async fn list_submitted(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.list_for_review(admin_id, SUBMITTED).await
    }

    async fn list_approved(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.list_for_review(admin_id, APPROVED).await
    }

    async fn list_rejected(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.list_for_review(admin_id, REJECTED).await
    }

    async fn decide(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        status: &'static str,
        reason: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = db::user_tx(&self.pool, admin_id).await?;
        let current: Option<(String, bool)> = sqlx::query_as(
            "
			SELECT status, coalesce(authority_expires_on < ($2::timestamptz AT TIME ZONE 'UTC')::date, false)
			FROM app.property_proofs WHERE id = $1",
        )
        .bind(proof_id)
        .bind(at)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed("read proof"))?;
        let (current, ended) = current.ok_or(Error::ProofNotFound)?;
        if current != SUBMITTED {
            return Err(Error::NotAwaitingReview);
        }
        if ended && status == APPROVED {
            return Err(Error::AuthorityExpired);
        }
        let updated = sqlx::query(
            "
			UPDATE app.property_proofs
			SET status = $1, reviewed_by = $2, reviewed_at = $3, rejection_reason = NULLIF($4, ''), updated_at = $3
			WHERE id = $5 AND status = 'submitted'",
        )
        .bind(status)
        .bind(admin_id)
        .bind(at)
        .bind(reason)
        .bind(proof_id)
        .execute(&mut *tx)
        .await
        .map_err(failed("decide proof"))?;
        if updated.rows_affected() == 0 {
            return Err(Error::NotAwaitingReview);
        }
        tx.commit().await?;
        Ok(())
    }

    async fn revoke(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        reason: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let mut tx = self.admin_action(admin_id).await?;
        let outcome: String = sqlx::query_scalar("SELECT app.revoke_property_proof($1, $2, $3)")
            .bind(proof_id)
            .bind(reason)
            .bind(at)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed("revoke property proof"))?;
        match outcome.as_str() {
            "done" => {}
            "forbidden" => return Err(Error::NotAdmin),
            "not_found" => return Err(Error::ProofNotFound),
            "wrong_state" => return Err(Error::NotApproved),
            _ => return Err(Error::UnknownOutcome("revoke property proof", outcome)),
        }
        tx.commit().await?;
        Ok(())
    }

    async fn overturn(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        note: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error> {
        let action = "approve rejected proof";
        let mut tx = self.admin_action(admin_id).await?;
        let outcome = sqlx::query_scalar("SELECT app.overturn_property_proof($1, $2, $3)")
            .bind(proof_id)
            .bind(note)
            .bind(at)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed(action))?;
        rejected_outcome(action, outcome)?;
        tx.commit().await?;
        Ok(())
    }

    async fn erase(&self, admin_id: Uuid, proof_id: Uuid, at: DateTime<Utc>) -> Result<(), Error> {
        let action = "erase rejected proof";
        let mut tx = self.admin_action(admin_id).await?;
        let outcome = sqlx::query_scalar("SELECT app.erase_rejected_property_proof($1, $2)")
            .bind(proof_id)
            .bind(at)
            .fetch_one(&mut *tx)
            .await
            .map_err(failed(action))?;
        rejected_outcome(action, outcome)?;
        tx.commit().await?;
        Ok(())
    }
}

#[async_trait]
impl FileRetentionStore for PostgresProofStore {
    async fn files_due_for_deletion(&self, batch_size: i32) -> Result<Vec<DueFile>, Error> {
        sqlx::query_as("SELECT id, object_key FROM app.property_proof_files_due_for_deletion($1)")
            .bind(batch_size)
            .fetch_all(&self.pool)
            .await
            .map_err(failed("list documents due for deletion"))
    }

    async fn mark_file_deleted(&self, proof_id: Uuid) -> Result<(), Error> {
        sqlx::query("SELECT app.mark_property_proof_file_deleted($1)")
            .bind(proof_id)
            .execute(&self.pool)
            .await
            .map_err(failed("mark document deleted"))?;
        Ok(())
    }
}

#[async_trait]
impl AuthorityStore for PostgresProofStore {
    async fn expire_authority(&self, today: DateTime<Utc>) -> Result<i32, Error> {
        sqlx::query_scalar("SELECT app.expire_property_authority($1::date)")
            .bind(today.format("%Y-%m-%d").to_string())
            .fetch_one(&self.pool)
            .await
            .map_err(failed("end expired listing permissions"))
    }
}

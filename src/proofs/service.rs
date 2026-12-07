use std::sync::{Arc, LazyLock};
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use regex::Regex;
use uuid::Uuid;

use super::authority::{checked_submission, known_document_type};
use super::*;
use crate::{reports, user_map};

const MAX_DOCUMENT_BYTES: i64 = 15 << 20;
const MAX_REASON_BYTES: usize = 500;
const MAX_OVERTURN_NOTE: usize = 1000;
const UPLOAD_URL_LIFETIME: Duration = Duration::from_secs(5 * 60);
const DOWNLOAD_URL_LIFETIME: Duration = Duration::from_secs(5 * 60);

static OBJECT_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9a-f-]{36}\.(pdf|jpg|png|webp|heic)$").expect("object key pattern")
});

fn extension_for(content_type: &str) -> Option<&'static str> {
    match content_type {
        "application/pdf" => Some(".pdf"),
        "image/jpeg" => Some(".jpg"),
        "image/png" => Some(".png"),
        "image/webp" => Some(".webp"),
        "image/heic" => Some(".heic"),
        _ => None,
    }
}

pub(super) fn key_prefix(listing_id: Uuid) -> String {
    format!("property-proofs/{listing_id}/")
}

fn valid_object_key(key: &str, listing_id: Uuid) -> bool {
    key.strip_prefix(&key_prefix(listing_id))
        .is_some_and(|name| OBJECT_KEY.is_match(name))
}

fn required_reason(reason: &str) -> Result<&str, Error> {
    let reason = reason.trim();
    if reason.is_empty() || reason.len() > MAX_REASON_BYTES {
        return Err(Error::ReasonRequired);
    }
    Ok(reason)
}

pub struct ProofService {
    pub(super) store: Arc<dyn Store>,
    objects: Option<Arc<dyn ObjectStore>>,
}

impl ProofService {
    pub fn new(store: Arc<dyn Store>, objects: Option<Arc<dyn ObjectStore>>) -> Self {
        Self { store, objects }
    }

    fn objects(&self) -> Result<&dyn ObjectStore, Error> {
        self.objects.as_deref().ok_or(Error::UploadsDisabled)
    }

    async fn require_owner(&self, host_id: Uuid, listing_id: Uuid) -> Result<(), Error> {
        if self.store.listing_host(host_id, listing_id).await? != host_id {
            return Err(Error::NotListingOwner);
        }
        Ok(())
    }

    pub async fn request_upload(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<UploadTicket, Error> {
        let objects = self.objects()?;
        let extension = extension_for(content_type)
            .filter(|_| size_bytes > 0 && size_bytes <= MAX_DOCUMENT_BYTES)
            .ok_or(Error::DocumentRejected)?;
        self.require_owner(host_id, listing_id).await?;
        let key = format!("{}{}{extension}", key_prefix(listing_id), Uuid::new_v4());
        let upload_url = objects
            .presign_upload(&key, content_type, size_bytes, UPLOAD_URL_LIFETIME)
            .await
            .map_err(|error| Error::Context("presign upload", error))?;
        Ok(UploadTicket {
            upload_url,
            object_key: key,
            content_type: content_type.to_owned(),
            expires_in: UPLOAD_URL_LIFETIME.as_secs(),
            max_bytes: MAX_DOCUMENT_BYTES,
        })
    }

    pub async fn submit(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        document_type: &str,
        object_key: &str,
    ) -> Result<Proof, Error> {
        let submission = Submission {
            relationship: OWNER.to_owned(),
            document_type: document_type.to_owned(),
            object_key: object_key.to_owned(),
            ..Submission::default()
        };
        self.submit_authority(host_id, listing_id, submission).await
    }

    pub async fn submit_authority(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        submission: Submission,
    ) -> Result<Proof, Error> {
        let objects = self.objects()?;
        if !known_document_type(&submission.document_type) {
            return Err(Error::InvalidDocument);
        }
        if !valid_object_key(&submission.object_key, listing_id) {
            return Err(Error::InvalidObjectKey);
        }
        if submission.attachments.iter().any(|attachment| {
            !valid_object_key(&attachment.object_key, listing_id)
                || attachment.object_key == submission.object_key
        }) {
            return Err(Error::InvalidObjectKey);
        }
        self.require_owner(host_id, listing_id).await?;
        let now = Utc::now();
        let submission = checked_submission(submission, now)?;
        let mut proof = Proof {
            id: Uuid::new_v4(),
            listing_id,
            host_id,
            document_type: submission.document_type,
            relationship: submission.relationship,
            owner_name: submission.owner_name,
            owner_contact: submission.owner_contact,
            expires_on: submission.expires_on,
            status: SUBMITTED.to_owned(),
            created_at: now,
            updated_at: now,
            ..Proof::default()
        };
        let keys: Vec<String> = std::iter::once(submission.object_key.clone())
            .chain(
                submission
                    .attachments
                    .iter()
                    .map(|attachment| attachment.object_key.clone()),
            )
            .collect();
        let mut sealed = Vec::new();
        let saved = async {
            let (key, info) =
                seal(objects, listing_id, &submission.object_key, &mut sealed).await?;
            proof.object_key = key;
            proof.content_type = info.content_type;
            proof.size_bytes = info.size;
            for attachment in submission.attachments {
                let (key, info) =
                    seal(objects, listing_id, &attachment.object_key, &mut sealed).await?;
                proof.attachments.push(Attachment {
                    id: Uuid::new_v4(),
                    kind: attachment.kind,
                    content_type: info.content_type,
                    size_bytes: info.size,
                    object_key: key,
                    url: String::new(),
                });
            }
            self.store.save(&proof).await
        }
        .await;
        match saved {
            Ok(()) => {
                discard_all(objects, &keys).await;
                Ok(proof)
            }
            Err(error) => {
                discard_all(objects, &sealed).await;
                Err(error)
            }
        }
    }

    pub async fn status(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<Proof>, Error> {
        self.require_owner(host_id, listing_id).await?;
        self.store.latest(host_id, listing_id).await
    }

    pub async fn is_admin(&self, account_id: Uuid) -> Result<bool, Error> {
        self.store.is_admin(account_id).await
    }

    async fn require_admin(&self, account_id: Uuid) -> Result<(), Error> {
        let admin = self
            .store
            .is_admin(account_id)
            .await
            .map_err(|error| Error::Context("check admin", Box::new(error)))?;
        if !admin {
            return Err(Error::NotAdmin);
        }
        Ok(())
    }

    pub async fn list_submitted(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.require_admin(admin_id).await?;
        let items = self.store.list_submitted(admin_id).await?;
        Ok(self.prepared(items, admin_id).await)
    }

    pub async fn list_approved(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.require_admin(admin_id).await?;
        let items = self.store.list_approved(admin_id).await?;
        Ok(self.prepared(items, admin_id).await)
    }

    pub async fn list_rejected(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.require_admin(admin_id).await?;
        let items = self.store.list_rejected(admin_id).await?;
        Ok(self.prepared(items, admin_id).await)
    }

    pub async fn overturn(&self, admin_id: Uuid, proof_id: Uuid, note: &str) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let note = note.trim();
        if note.is_empty() || note.chars().count() > MAX_OVERTURN_NOTE {
            return Err(Error::NoteRequired);
        }
        self.store
            .overturn(admin_id, proof_id, note, Utc::now())
            .await?;
        tracing::info!(%proof_id, %admin_id, "rejected property proof approved");
        Ok(())
    }

    pub async fn erase(&self, admin_id: Uuid, proof_id: Uuid) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        self.store.erase(admin_id, proof_id, Utc::now()).await?;
        tracing::info!(%proof_id, %admin_id, "rejected property proof erased");
        Ok(())
    }

    pub async fn revoke(&self, admin_id: Uuid, proof_id: Uuid, reason: &str) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let reason = required_reason(reason)?;
        self.store
            .revoke(admin_id, proof_id, reason, Utc::now())
            .await?;
        tracing::info!(%proof_id, %admin_id, "property proof revoked");
        Ok(())
    }

    pub async fn decide(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        decision: &str,
        reason: &str,
    ) -> Result<(), Error> {
        self.require_admin(admin_id).await?;
        let (status, reason) = match decision {
            APPROVE => (APPROVED, ""),
            REJECT => (REJECTED, required_reason(reason)?),
            _ => return Err(Error::InvalidDecision),
        };
        self.store
            .decide(admin_id, proof_id, status, reason, Utc::now())
            .await?;
        tracing::info!(%proof_id, %admin_id, status, "property proof decided");
        Ok(())
    }

    async fn prepared(&self, mut items: Vec<ReviewItem>, admin_id: Uuid) -> Vec<ReviewItem> {
        for item in &mut items {
            item.own_listing = item.proof.host_id == admin_id;
            item.document_url = self.signed_download(&item.proof.object_key).await;
            item.cover_url = self.signed_download(&item.cover_key).await;
            for attachment in &mut item.proof.attachments {
                attachment.url = self.signed_download(&attachment.object_key).await;
            }
        }
        items
    }

    async fn signed_download(&self, key: &str) -> String {
        let Some(objects) = self.objects.as_deref().filter(|_| !key.is_empty()) else {
            return String::new();
        };
        match objects.presign_download(key, DOWNLOAD_URL_LIFETIME).await {
            Ok(url) => url,
            Err(error) => {
                tracing::error!(%error, "presign proof download");
                String::new()
            }
        }
    }
}

async fn seal(
    objects: &dyn ObjectStore,
    listing_id: Uuid,
    key: &str,
    sealed: &mut Vec<String>,
) -> Result<(String, ObjectInfo), Error> {
    uploaded(objects, key).await?;
    let extension = key.rsplit_once('.').map_or("", |(_, extension)| extension);
    let sealed_key = format!("{}{}.{extension}", key_prefix(listing_id), Uuid::new_v4());
    objects
        .copy(key, &sealed_key, MAX_DOCUMENT_BYTES)
        .await
        .map_err(Error::Seal)?;
    sealed.push(sealed_key.clone());
    let info = uploaded(objects, &sealed_key).await?;
    Ok((sealed_key, info))
}

async fn discard_all(objects: &dyn ObjectStore, keys: &[String]) {
    for key in keys {
        discard(objects, key).await;
    }
}

async fn discard(objects: &dyn ObjectStore, key: &str) {
    if let Err(error) = objects.remove(key).await {
        tracing::warn!(%error, "could not remove document");
    }
}

async fn uploaded(objects: &dyn ObjectStore, object_key: &str) -> Result<ObjectInfo, Error> {
    let info = objects
        .stat(object_key)
        .await
        .map_err(|_| Error::NotUploaded)?;
    if extension_for(&info.content_type).is_none()
        || info.size <= 0
        || info.size > MAX_DOCUMENT_BYTES
    {
        discard(objects, object_key).await;
        return Err(Error::DocumentRejected);
    }
    Ok(info)
}

#[async_trait]
impl HostProofs for ProofService {
    async fn request_upload(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<UploadTicket, Error> {
        self.request_upload(host_id, listing_id, content_type, size_bytes)
            .await
    }

    async fn submit_authority(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        submission: Submission,
    ) -> Result<Proof, Error> {
        self.submit_authority(host_id, listing_id, submission).await
    }

    async fn status(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<Proof>, Error> {
        self.status(host_id, listing_id).await
    }
}

#[async_trait]
impl AdminChecker for ProofService {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, Error> {
        self.is_admin(account_id).await
    }
}

#[async_trait]
impl user_map::AdminChecker for ProofService {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError> {
        Ok(self.is_admin(account_id).await?)
    }
}

#[async_trait]
impl reports::AdminChecker for ProofService {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError> {
        Ok(self.is_admin(account_id).await?)
    }
}

#[async_trait]
impl ReviewQueue for ProofService {
    async fn list_submitted(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.list_submitted(admin_id).await
    }

    async fn decide(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        decision: &str,
        reason: &str,
    ) -> Result<(), Error> {
        self.decide(admin_id, proof_id, decision, reason).await
    }

    async fn list_approved(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.list_approved(admin_id).await
    }

    async fn list_rejected(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error> {
        self.list_rejected(admin_id).await
    }

    async fn revoke(&self, admin_id: Uuid, proof_id: Uuid, reason: &str) -> Result<(), Error> {
        self.revoke(admin_id, proof_id, reason).await
    }

    async fn overturn(&self, admin_id: Uuid, proof_id: Uuid, note: &str) -> Result<(), Error> {
        self.overturn(admin_id, proof_id, note).await
    }

    async fn erase(&self, admin_id: Uuid, proof_id: Uuid) -> Result<(), Error> {
        self.erase(admin_id, proof_id).await
    }
}

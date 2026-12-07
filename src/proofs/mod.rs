mod authority;
mod http;
mod retention;
mod service;
mod store;

use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::auth::BoxError;
use crate::object_store;
use crate::web;

pub use http::{
    ProofApi, decide, erase, list_for_review, me, overturn, request_upload, revoke, status, submit,
};
pub use retention::FileRetentionService;
pub use service::ProofService;
pub use store::PostgresProofStore;

pub const UTILITY_BILL: &str = "utility_bill";
pub const DEED: &str = "deed";
pub const LEASE: &str = "lease";
pub const PROPERTY_TAX_BILL: &str = "property_tax_bill";

pub const SUBMITTED: &str = "submitted";
pub const APPROVED: &str = "approved";
pub const REJECTED: &str = "rejected";

pub const APPROVE: &str = "approve";
pub const REJECT: &str = "reject";

pub const OWNER: &str = "owner";
pub const COMPANY_OWNER: &str = "company_owner";
pub const PROPERTY_MANAGER: &str = "property_manager";
pub const RENTER: &str = "renter";

pub const COMPANY_REGISTRATION: &str = "company_registration";
pub const SIGNING_AUTHORIZATION: &str = "signing_authorization";
pub const MANAGEMENT_AGREEMENT: &str = "management_agreement";
pub const LANDLORD_PERMISSION: &str = "landlord_permission";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("document uploads are not available")]
    UploadsDisabled,
    #[error("document must be a PDF or image up to 15 MB")]
    DocumentRejected,
    #[error("unknown document type")]
    InvalidDocument,
    #[error("invalid document key")]
    InvalidObjectKey,
    #[error("document has not been uploaded")]
    NotUploaded,
    #[error("seal document: {0}")]
    Seal(BoxError),
    #[error("listing not found")]
    ListingNotFound,
    #[error("only the host can submit proof for this listing")]
    NotListingOwner,
    #[error("a proof is already waiting for review")]
    ProofPending,
    #[error("admin access required")]
    NotAdmin,
    #[error("proof not found")]
    ProofNotFound,
    #[error("proof is not awaiting review")]
    NotAwaitingReview,
    #[error("decision must be approve or reject")]
    InvalidDecision,
    #[error("a rejection needs a reason of 500 characters or fewer")]
    ReasonRequired,
    #[error("proof is not approved")]
    NotApproved,
    #[error("proof is not rejected")]
    NotRejected,
    #[error("write why you are approving it, in up to 1000 characters")]
    NoteRequired,
    #[error("this document was erased, so it cannot be approved")]
    DocumentErased,
    #[error("this listing has a newer document")]
    Superseded,
    #[error("choose how you are connected to this home")]
    InvalidRelationship,
    #[error("that document does not work for your connection to this home")]
    WrongDocument,
    #[error("add each required document once")]
    Attachments,
    #[error("add the owner's name and an email or phone number")]
    OwnerDetails,
    #[error("add the date your permission ends, in the future")]
    Expiry,
    #[error("the permission on this proof has already ended")]
    AuthorityExpired,
    #[error("{0}: {1}")]
    Context(&'static str, #[source] BoxError),
    #[error("{0}: unknown outcome {1:?}")]
    UnknownOutcome(&'static str, String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Proof {
    pub id: Uuid,
    pub listing_id: Uuid,
    pub host_id: Uuid,
    pub document_type: String,
    pub relationship: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub owner_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub owner_contact: String,
    #[serde(
        rename = "authority_expires_on",
        skip_serializing_if = "String::is_empty"
    )]
    pub expires_on: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    pub content_type: String,
    pub size_bytes: i64,
    pub status: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub rejection_reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_by: Option<Uuid>,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "web::rfc3339_option"
    )]
    pub reviewed_at: Option<DateTime<Utc>>,
    pub auto_approved: bool,
    #[serde(serialize_with = "web::rfc3339")]
    pub created_at: DateTime<Utc>,
    #[serde(serialize_with = "web::rfc3339")]
    pub updated_at: DateTime<Utc>,
    #[serde(skip)]
    pub object_key: String,
    #[serde(skip)]
    pub address_key: Option<String>,
    #[serde(skip)]
    pub unit_key: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ReviewItem {
    #[serde(flatten)]
    pub proof: Proof,
    pub listing_title: String,
    pub address_line1: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub address_line2: String,
    pub city: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub region: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub postal_code: String,
    pub country_code: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id_first_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id_middle_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id_last_name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub id_name_suffix: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub document_url: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub host_name: String,
    #[serde(skip)]
    pub cover_key: String,
    #[serde(rename = "cover_photo_url", skip_serializing_if = "String::is_empty")]
    pub cover_url: String,
    pub own_listing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scan: Option<DocumentScan>,
    pub withdrawn: bool,
    pub erasing: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub overturn_note: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DocumentScan {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub found_name: String,
    pub name_verdict: String,
    pub address_matched: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub error: String,
    #[serde(serialize_with = "web::rfc3339")]
    pub scanned_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UploadTicket {
    pub upload_url: String,
    pub object_key: String,
    pub content_type: String,
    #[serde(rename = "expires_in_seconds")]
    pub expires_in: u64,
    pub max_bytes: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ObjectInfo {
    pub size: i64,
    pub content_type: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Attachment {
    #[serde(skip)]
    pub id: Uuid,
    pub kind: String,
    #[serde(skip)]
    pub content_type: String,
    #[serde(skip)]
    pub size_bytes: i64,
    #[serde(skip)]
    pub object_key: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub url: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SubmittedAttachment {
    #[serde(deserialize_with = "web::null_as_default")]
    pub kind: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub object_key: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Submission {
    #[serde(deserialize_with = "web::null_as_default")]
    pub relationship: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub document_type: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub object_key: String,
    #[serde(deserialize_with = "submitted_attachments")]
    pub attachments: Vec<SubmittedAttachment>,
    #[serde(deserialize_with = "web::null_as_default")]
    pub owner_name: String,
    #[serde(deserialize_with = "web::null_as_default")]
    pub owner_contact: String,
    #[serde(
        rename = "authority_expires_on",
        deserialize_with = "web::null_as_default"
    )]
    pub expires_on: String,
}

fn submitted_attachments<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<SubmittedAttachment>, D::Error> {
    Option::<Vec<Option<serde_json::Map<String, serde_json::Value>>>>::deserialize(deserializer)?
        .unwrap_or_default()
        .into_iter()
        .map(|entry| match entry {
            Some(fields) => serde_json::from_value(serde_json::Value::Object(fields))
                .map_err(serde::de::Error::custom),
            None => Ok(SubmittedAttachment::default()),
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct DueFile {
    #[sqlx(rename = "id")]
    pub proof_id: Uuid,
    pub object_key: String,
}

#[async_trait]
pub trait ObjectStore: Send + Sync {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> Result<String, BoxError>;
    async fn presign_download(&self, key: &str, expires: Duration) -> Result<String, BoxError>;
    async fn stat(&self, key: &str) -> Result<ObjectInfo, BoxError>;
    async fn remove(&self, key: &str) -> Result<(), BoxError>;
    async fn copy(&self, from: &str, to: &str, max_bytes: i64) -> Result<(), BoxError>;
}

#[async_trait]
pub trait Store: Send + Sync {
    async fn listing_host(&self, acting_id: Uuid, listing_id: Uuid) -> Result<Uuid, Error>;
    async fn save(&self, proof: &Proof) -> Result<(), Error>;
    async fn latest(&self, acting_id: Uuid, listing_id: Uuid) -> Result<Option<Proof>, Error>;
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, Error>;
    async fn list_submitted(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error>;
    async fn decide(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        status: &'static str,
        reason: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn list_approved(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error>;
    async fn list_rejected(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error>;
    async fn revoke(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        reason: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn overturn(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        note: &str,
        at: DateTime<Utc>,
    ) -> Result<(), Error>;
    async fn erase(&self, admin_id: Uuid, proof_id: Uuid, at: DateTime<Utc>) -> Result<(), Error>;
}

#[async_trait]
pub trait HostProofs: Send + Sync {
    async fn request_upload(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        content_type: &str,
        size_bytes: i64,
    ) -> Result<UploadTicket, Error>;
    async fn submit_authority(
        &self,
        host_id: Uuid,
        listing_id: Uuid,
        submission: Submission,
    ) -> Result<Proof, Error>;
    async fn status(&self, host_id: Uuid, listing_id: Uuid) -> Result<Option<Proof>, Error>;
}

#[async_trait]
pub trait AdminChecker: Send + Sync {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, Error>;
}

#[async_trait]
pub trait ReviewQueue: Send + Sync {
    async fn list_submitted(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error>;
    async fn decide(
        &self,
        admin_id: Uuid,
        proof_id: Uuid,
        decision: &str,
        reason: &str,
    ) -> Result<(), Error>;
    async fn list_approved(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error>;
    async fn list_rejected(&self, admin_id: Uuid) -> Result<Vec<ReviewItem>, Error>;
    async fn revoke(&self, admin_id: Uuid, proof_id: Uuid, reason: &str) -> Result<(), Error>;
    async fn overturn(&self, admin_id: Uuid, proof_id: Uuid, note: &str) -> Result<(), Error>;
    async fn erase(&self, admin_id: Uuid, proof_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait AuthorityStore: Send + Sync {
    async fn expire_authority(&self, today: DateTime<Utc>) -> Result<i32, Error>;
}

#[async_trait]
pub trait FileRetentionStore: AuthorityStore {
    async fn files_due_for_deletion(&self, batch_size: i32) -> Result<Vec<DueFile>, Error>;
    async fn mark_file_deleted(&self, proof_id: Uuid) -> Result<(), Error>;
}

#[async_trait]
pub trait FileRemover: Send + Sync {
    async fn remove(&self, key: &str) -> Result<(), BoxError>;
}

pub struct StoredProofObjects(std::sync::Arc<dyn object_store::Store>);

impl StoredProofObjects {
    pub fn new(store: std::sync::Arc<dyn object_store::Store>) -> Self {
        Self(store)
    }
}

#[async_trait]
impl ObjectStore for StoredProofObjects {
    async fn presign_upload(
        &self,
        key: &str,
        content_type: &str,
        size_bytes: i64,
        expires: Duration,
    ) -> Result<String, BoxError> {
        Ok(self
            .0
            .presign_upload(key, content_type, size_bytes, expires)
            .await?)
    }

    async fn presign_download(&self, key: &str, expires: Duration) -> Result<String, BoxError> {
        Ok(self.0.presign_download(key, expires).await?)
    }

    async fn stat(&self, key: &str) -> Result<ObjectInfo, BoxError> {
        let info = self.0.stat(key).await?;
        Ok(ObjectInfo {
            size: info.size,
            content_type: info.content_type,
        })
    }

    async fn remove(&self, key: &str) -> Result<(), BoxError> {
        Ok(self.0.remove(key).await?)
    }

    async fn copy(&self, from: &str, to: &str, max_bytes: i64) -> Result<(), BoxError> {
        let info = self.0.stat(from).await?;
        let data = self.0.read(from, u64::try_from(max_bytes)?).await?;
        Ok(self.0.write(to, &info.content_type, data).await?)
    }
}

#[async_trait]
impl FileRemover for StoredProofObjects {
    async fn remove(&self, key: &str) -> Result<(), BoxError> {
        Ok(self.0.remove(key).await?)
    }
}

#[cfg(test)]
mod tests;
